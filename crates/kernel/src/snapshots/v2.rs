//! Versioned SQL snapshot membership. The caller owns the encompassing transaction.

use super::SNAPSHOTS;
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::publication_storage::{self as pubs, Publication};
#[cfg(test)]
use crate::storage::FORMAT;
use crate::storage::View;
use crate::types::{Error, Result, Schema, storage};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const ACCOUNTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("snapshot_accounts_v2");
const DATABASES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("snapshot_databases_v2");
const TABLES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("snapshot_tables_v2");
const MAX_RECORD: usize = 16 * 1024 * 1024;
const MAX_MEMBERS: usize = 1_000_000;
const MAX_MEMBER_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Scope {
    Table,
    Database,
    Account,
    Cluster,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Header {
    pub name: String,
    pub id: u64,
    pub order: u64,
    pub owner: u64,
    pub creator: String,
    pub created_time: String,
    pub scope: Scope,
    pub target_database_id: Option<u64>,
    pub target_table_id: Option<u64>,
    pub account_count: u64,
    pub database_count: u64,
    pub table_count: u64,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    pub tenant: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<AccountRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publications: Option<Vec<Publication>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRecovery {
    pub admin: String,
    pub verifier: [u8; 20],
    pub comment: String,
}

impl std::fmt::Debug for AccountRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountRecovery(<redacted>)")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Database {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_sql: Option<String>,
    pub tenant: u64,
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum RelationStorage {
    View(FrozenView),
    LegacyCopy {
        relation: String,
    },
    Column {
        read_seq: u64,
        generation: u64,
        schema_version: u64,
        manifest_digest: [u8; 32],
        private_delta_count: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapshotRelation {
    pub snapshot_id: u64,
    pub tenant: u64,
    pub database_id: u64,
    pub database: String,
    pub table_id: u64,
    pub table: String,
    pub schema: Schema,
    pub auto_increment_next: BTreeMap<usize, u64>,
    pub storage: RelationStorage,
}

#[derive(Clone, Debug)]
pub(crate) struct Catalog {
    pub header: Header,
    pub accounts: Vec<Account>,
    pub databases: Vec<Database>,
    pub tables: Vec<SnapshotRelation>,
}

fn encode<T: Serialize>(magic: &[u8; 4], value: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value).map_err(storage)?;
    if payload.len() > MAX_RECORD {
        return Err(storage("snapshot record exceeds size limit"));
    }
    let mut out = Vec::with_capacity(14 + payload.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode<T: DeserializeOwned>(magic: &[u8; 4], bytes: &[u8]) -> Result<T> {
    if bytes.len() < 14 || &bytes[..4] != magic || bytes[4..6] != 1u16.to_le_bytes() {
        return Err(storage("invalid snapshot record header"));
    }
    let len = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    if len > MAX_RECORD
        || len != bytes.len() - 14
        || u32::from_le_bytes(bytes[10..14].try_into().unwrap()) != crc32fast::hash(&bytes[14..])
    {
        return Err(storage("invalid snapshot record length or checksum"));
    }
    serde_json::from_slice(&bytes[14..]).map_err(storage)
}

fn decode_relation(bytes: &[u8]) -> Result<SnapshotRelation> {
    let value: SnapshotRelation = decode(b"MST2", bytes)?;
    // Schema is shared with older formats and accepts unknown fields there.
    // V2 is strict even inside that nested value.
    let payload: serde_json::Value = serde_json::from_slice(&bytes[14..]).map_err(storage)?;
    if serde_json::to_value(&value).map_err(storage)? != payload {
        return Err(storage("noncanonical or unknown snapshot table fields"));
    }
    Ok(value)
}

fn key(id: u64, tenant: u64, object: Option<u64>) -> Vec<u8> {
    let mut key = Vec::with_capacity(if object.is_some() { 24 } else { 16 });
    key.extend_from_slice(&id.to_be_bytes());
    key.extend_from_slice(&tenant.to_be_bytes());
    if let Some(object) = object {
        key.extend_from_slice(&object.to_be_bytes());
    }
    key
}

type Entry = (Vec<u8>, Vec<u8>);

fn digest(groups: &[&[Entry]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for group in groups {
        for (key, value) in *group {
            hash.update((key.len() as u32).to_be_bytes());
            hash.update(key);
            hash.update((value.len() as u32).to_be_bytes());
            hash.update(value);
        }
    }
    hash.finalize().into()
}

fn valid_name(name: &str) -> bool {
    crate::schema::ident(name).ok().as_deref() == Some(name)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrozenView {
    sql: String,
    pub source: String,
    pub invoker: bool,
}

impl std::fmt::Debug for FrozenView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FrozenView(<redacted>)")
    }
}

impl FrozenView {
    pub(super) fn query(&self) -> Result<sqlparser::ast::Query> {
        let crate::sql::Command::Select(query, 0) = crate::sql::compile_stored(&self.sql, false)?
        else {
            return Err(storage("invalid snapshot view definition"));
        };
        Ok(query)
    }

    fn dependencies(&self, db: &str) -> Result<Vec<String>> {
        let query = self.query()?;
        if self.source.is_empty()
            || db == "default"
            || query.with.is_some()
            || !matches!(*query.body, sqlparser::ast::SetExpr::Select(_))
            || crate::query::has_subquery(&query)
            || crate::sql::has_derived(&query)
            || crate::sql::has_snapshot_sources(&query)
        {
            return Err(Error::unsupported(
                "snapshot view requires local base tables",
            ));
        }
        let mut tables = Vec::new();
        for source in crate::sql::sources(&query)? {
            let qualified = crate::schema::table_name(crate::sql::relation(&source)?, db)?;
            let (database, table) = qualified
                .split_once('.')
                .ok_or_else(|| storage("invalid view source"))?;
            if database != db {
                return Err(Error::unsupported("cross-database snapshot view"));
            }
            tables.push(table.to_owned());
        }
        Ok(tables)
    }

    pub(super) fn capture(view: &View<'_>, db: &str, table: &str) -> Result<Self> {
        let definition = crate::views::definition(view, &format!("{db}.{table}"))?
            .ok_or_else(|| storage("missing view definition"))?;
        if definition.role.is_some() || definition.creator.is_some() || definition.database != db {
            return Err(Error::unsupported(
                "snapshot view requires a local administrator definition",
            ));
        }
        let frozen = Self {
            sql: definition.sql,
            source: definition
                .source
                .ok_or_else(|| Error::unsupported("missing view creation source"))?,
            invoker: definition.invoker,
        };
        for base in frozen.dependencies(db)? {
            if view.column_table(&format!("{db}.{base}"))?.is_none() {
                return Err(Error::unsupported(
                    "snapshot view requires column base tables",
                ));
            }
        }
        Ok(frozen)
    }
}

fn validate(catalog: &Catalog) -> Result<()> {
    let h = &catalog.header;
    if h.id == 0
        || h.order <= 100
        || !valid_name(&h.name)
        || crate::timestamp::primary(&h.created_time).is_err()
        || catalog.accounts.len() > MAX_MEMBERS
        || catalog.databases.len() > MAX_MEMBERS
        || catalog.tables.len() > MAX_MEMBERS
    {
        return Err(storage("invalid snapshot header"));
    }
    match h.scope {
        Scope::Table if h.target_database_id.is_some() && h.target_table_id.is_some() => {}
        Scope::Database if h.target_database_id.is_some() && h.target_table_id.is_none() => {}
        Scope::Account if h.target_database_id.is_none() && h.target_table_id.is_none() => {}
        Scope::Cluster
            if h.owner == 0 && h.target_database_id.is_none() && h.target_table_id.is_none() => {}
        _ => return Err(storage("invalid snapshot target")),
    }
    let mut tenants = BTreeSet::new();
    let mut databases = BTreeSet::new();
    let mut database_by_id = BTreeMap::new();
    let mut database_names = BTreeSet::new();
    let mut table_ids = BTreeSet::new();
    let mut table_names = BTreeMap::new();
    let mut account_names = BTreeSet::new();
    let mut copy_databases = BTreeMap::new();
    let mut copy_sources = BTreeMap::new();
    for a in &catalog.accounts {
        if a.recovery.as_ref().is_some_and(|r| {
            !matches!(h.scope, Scope::Account | Scope::Cluster)
                || a.tenant == 0
                || a.name.eq_ignore_ascii_case("sys")
                || r.admin.is_empty()
                || r.admin.chars().count() > 300
                || r.admin.trim() != r.admin
                || r.admin
                    .chars()
                    .any(|c| c.is_control() || c == ':' || c == '#')
                || r.comment.chars().count() > 256
        }) || a.tenant == super::INTERNAL_TENANT
            || !valid_name(&a.name)
            || !tenants.insert(a.tenant)
            || !account_names.insert(&a.name)
            || h.scope != Scope::Cluster && a.tenant != h.owner
        {
            return Err(storage("invalid snapshot account member"));
        }
    }
    for d in &catalog.databases {
        if d.id == 0
            || d.create_sql
                .as_ref()
                .is_some_and(|s| s.len() > crate::types::MAX_SQL_REQUEST)
            || !valid_name(&d.name)
            || !tenants.contains(&d.tenant)
            || !databases.insert((d.tenant, d.id))
            || !database_names.insert((d.tenant, &d.name))
            || matches!(h.scope, Scope::Table | Scope::Database)
                && Some(d.id) != h.target_database_id
        {
            return Err(storage("invalid snapshot database member"));
        }
        database_by_id.insert((d.tenant, d.id), d.name.as_str());
    }
    let mut publication_budget = pubs::Budget::default();
    let with_publications = catalog.accounts.iter().any(|a| a.publications.is_some());
    for account in &catalog.accounts {
        let Some(publications) = &account.publications else {
            if with_publications {
                return Err(storage("incomplete cluster publication catalog"));
            }
            continue;
        };
        if h.scope != Scope::Cluster || publications.windows(2).any(|w| w[0].name >= w[1].name) {
            return Err(storage("invalid cluster publication catalog"));
        }
        for record in publications {
            let bytes = serde_json::to_vec(record).map_err(storage)?;
            pubs::check_record_size(&bytes)?;
            publication_budget
                .charge(bytes.len() + pubs::publication_key(record.tenant, &record.name).len())?;
            if record.tenant != account.tenant
                || record.account != account.name
                || !record.valid_metadata()
                || !database_names.contains(&(account.tenant, &record.database))
                || record.database == "default"
            {
                return Err(storage("invalid snapshot publication"));
            }
        }
    }
    for t in &catalog.tables {
        if t.snapshot_id != h.id
            || t.table_id == 0
            || !valid_name(&t.table)
            || t.schema.view != matches!(t.storage, RelationStorage::View(_))
            || t.schema.id != Some(t.table_id)
            || t.schema
                .indexes
                .iter()
                .any(|index| !index.valid_key_storage(&t.schema))
            || t.schema.database_id != Some(t.database_id)
            || database_by_id.get(&(t.tenant, t.database_id)).copied() != Some(t.database.as_str())
            || !table_ids.insert((t.tenant, t.table_id))
            || table_names
                .insert((t.tenant, t.database_id, t.table.as_str()), t)
                .is_some()
            || !t.auto_increment_next.keys().copied().eq(t
                .schema
                .fields
                .iter()
                .enumerate()
                .filter_map(|(column, field)| field.auto_increment.then_some(column)))
        {
            return Err(storage("invalid snapshot table member"));
        }
        if let RelationStorage::LegacyCopy { relation } = &t.storage {
            let (database, table) = relation
                .split_once('.')
                .ok_or_else(|| storage("invalid snapshot copy relation"))?;
            let prefix = format!("__mors_s{:x}d", h.id);
            let ordinal = database
                .strip_prefix(&prefix)
                .and_then(|v| usize::from_str_radix(v, 16).ok());
            if table != t.table
                || ordinal.is_none_or(|n| super::internal_database(h.id, n) != database)
            {
                return Err(storage("invalid snapshot copy relation"));
            }
            let source = (t.tenant, t.database_id);
            if copy_databases
                .insert(source, database)
                .is_some_and(|old| old != database)
                || copy_sources
                    .insert(database, source)
                    .is_some_and(|old| old != source)
            {
                return Err(storage("snapshot copy database identity mismatch"));
            }
        }
    }
    // Resolve dependencies only inside the frozen database. IDs on the
    // destination are newly allocated, so no live catalog lookup is safe.
    for child in &catalog.tables {
        if let RelationStorage::View(definition) = &child.storage {
            if h.scope == Scope::Table
                || !child.schema.primary.is_empty()
                || !child.schema.indexes.is_empty()
                || !child.schema.foreign_keys.is_empty()
                || child.schema.sequence.is_some()
                || !child.auto_increment_next.is_empty()
                || child.schema.fields.is_empty()
            {
                return Err(storage("invalid snapshot view schema"));
            }
            for name in definition
                .dependencies(&child.database)
                .map_err(|_| storage("invalid snapshot view dependency"))?
            {
                if !table_names
                    .get(&(child.tenant, child.database_id, name.as_str()))
                    .is_some_and(|member| matches!(member.storage, RelationStorage::Column { .. }))
                {
                    return Err(storage("missing snapshot view base table"));
                }
            }
        }
        for fk in &child.schema.foreign_keys {
            let (database, table) = fk
                .foreign_table
                .split_once('.')
                .ok_or_else(|| storage("unqualified snapshot foreign key"))?;
            let parent = table_names
                .get(&(child.tenant, child.database_id, table))
                .ok_or_else(|| storage("missing snapshot foreign key parent"))?;
            if h.scope == Scope::Table
                || database != child.database
                || database == "default"
                || !matches!(child.storage, RelationStorage::Column { .. })
                || !matches!(parent.storage, RelationStorage::Column { .. })
                || fk.columns.is_empty()
                || fk.columns.len() != fk.referred_columns.len()
            {
                return Err(storage("invalid snapshot foreign key scope"));
            }
            let referenced =
                crate::foreign_keys::referenced_key(&parent.schema, &fk.referred_columns)
                    .map_err(|_| storage("invalid snapshot foreign key target"))?;
            for (&local, remote) in fk.columns.iter().zip(referenced) {
                if !child.schema.fields.get(local).is_some_and(|field| {
                    crate::foreign_keys::same_type(&field.kind, &parent.schema.fields[remote].kind)
                }) {
                    return Err(storage("invalid snapshot foreign key column"));
                }
            }
        }
    }
    if !tenants.contains(&h.owner)
        || matches!(h.scope, Scope::Table | Scope::Database)
            && !databases.contains(&(h.owner, h.target_database_id.unwrap()))
        || h.scope == Scope::Table && !table_ids.contains(&(h.owner, h.target_table_id.unwrap()))
    {
        return Err(storage("missing snapshot target"));
    }
    Ok(())
}

fn encoded(catalog: &Catalog) -> Result<(Vec<Entry>, Vec<Entry>, Vec<Entry>)> {
    validate(catalog)?;
    let id = catalog.header.id;
    fn collect(entries: impl Iterator<Item = Result<Entry>>) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for entry in entries {
            let entry = entry?;
            bytes = bytes
                .checked_add(entry.0.len() + entry.1.len())
                .ok_or_else(|| storage("snapshot member size overflow"))?;
            if bytes > MAX_MEMBER_BYTES {
                return Err(Error::resource("snapshot member budget exceeded"));
            }
            out.push(entry);
        }
        out.sort_by(|x, y| x.0.cmp(&y.0));
        Ok(out)
    }
    let a = collect(
        catalog
            .accounts
            .iter()
            .map(|v| Ok((key(id, v.tenant, None), encode(b"MSA1", v)?))),
    )?;
    let d = collect(
        catalog
            .databases
            .iter()
            .map(|v| Ok((key(id, v.tenant, Some(v.id)), encode(b"MSD1", v)?))),
    )?;
    let t = collect(
        catalog
            .tables
            .iter()
            .map(|v| Ok((key(id, v.tenant, Some(v.table_id)), encode(b"MST2", v)?))),
    )?;
    Ok((a, d, t))
}

/// Stage a complete catalog in the caller's write transaction. The caller must
/// stage and validate all column roots before publishing this header.
pub(crate) fn write_catalog(tx: &WriteTransaction, mut catalog: Catalog) -> Result<()> {
    let (accounts, databases, tables) = encoded(&catalog)?;
    let h = &mut catalog.header;
    h.account_count = accounts.len() as u64;
    h.database_count = databases.len() as u64;
    h.table_count = tables.len() as u64;
    h.digest = digest(&[&accounts, &databases, &tables]);
    if tx
        .open_table(SNAPSHOTS)
        .map_err(storage)?
        .get(h.name.as_str())
        .map_err(storage)?
        .is_some()
    {
        return Err(storage("snapshot already exists"));
    }
    let header = encode(b"MSH2", h)?;
    for (definition, entries) in [
        (ACCOUNTS, accounts),
        (DATABASES, databases),
        (TABLES, tables),
    ] {
        let mut table = tx.open_table(definition).map_err(storage)?;
        for (key, value) in entries {
            if table.get(key.as_slice()).map_err(storage)?.is_some() {
                return Err(storage("duplicate snapshot member"));
            }
            table
                .insert(key.as_slice(), value.as_slice())
                .map_err(storage)?;
        }
    }
    tx.open_table(SNAPSHOTS)
        .map_err(storage)?
        .insert(h.name.as_str(), header.as_slice())
        .map_err(storage)?;
    Ok(())
}

fn members(
    view: &View<'_>,
    definition: TableDefinition<&'static [u8], &'static [u8]>,
    id: u64,
) -> Result<Vec<Entry>> {
    let prefix = id.to_be_bytes();
    let mut entries = Vec::new();
    let mut bytes = 0usize;
    macro_rules! collect {
        ($tx:expr) => {{
            let table = $tx.open_table(definition).map_err(storage)?;
            for entry in table.range(prefix.as_slice()..).map_err(storage)? {
                let (key, value) = entry.map_err(storage)?;
                if !key.value().starts_with(&prefix) {
                    break;
                }
                {
                    if entries.len() >= MAX_MEMBERS || value.value().len() > MAX_RECORD + 14 {
                        return Err(storage("snapshot member limit exceeded"));
                    }
                    bytes = bytes
                        .checked_add(key.value().len() + value.value().len())
                        .ok_or_else(|| storage("snapshot member size overflow"))?;
                    if bytes > MAX_MEMBER_BYTES {
                        return Err(Error::resource("snapshot member budget exceeded"));
                    }
                    entries.push((key.value().to_vec(), value.value().to_vec()));
                }
            }
        }};
    }
    match view {
        View::Read(tx, _, _) => collect!(tx),
        View::Write(tx, _, _) => collect!(tx),
    }
    Ok(entries)
}

/// Return None only for a V1 record, so callers can retain its existing path.
pub(crate) fn load(view: &View<'_>, name: &str) -> Result<Option<Catalog>> {
    let bytes = match view {
        View::Read(tx, _, _) => tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .map(|v| v.value().to_vec()),
        View::Write(tx, _, _) => tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .map(|v| v.value().to_vec()),
    }
    .ok_or_else(|| {
        Error::new(
            20101,
            "HY000",
            format!("internal error: snapshot {name} does not exist"),
        )
    })?;
    if !bytes.starts_with(b"MSH2") {
        let legacy = super::decode(&bytes)?;
        if legacy.name != name {
            return Err(storage("snapshot header name mismatch"));
        }
        return Ok(None);
    }
    let header: Header = decode(b"MSH2", &bytes)?;
    if header.name != name {
        return Err(storage("snapshot header name mismatch"));
    }
    let a = members(view, ACCOUNTS, header.id)?;
    let d = members(view, DATABASES, header.id)?;
    let t = members(view, TABLES, header.id)?;
    if (a.len() as u64, d.len() as u64, t.len() as u64)
        != (
            header.account_count,
            header.database_count,
            header.table_count,
        )
        || digest(&[&a, &d, &t]) != header.digest
    {
        return Err(storage("snapshot member count or digest mismatch"));
    }
    let mut accounts = Vec::with_capacity(a.len());
    let mut databases = Vec::with_capacity(d.len());
    let mut tables = Vec::with_capacity(t.len());
    for (k, v) in a {
        let value: Account = decode(b"MSA1", &v)?;
        if k != key(header.id, value.tenant, None) {
            return Err(storage("snapshot account key mismatch"));
        }
        accounts.push(value);
    }
    for (k, v) in d {
        let value: Database = decode(b"MSD1", &v)?;
        if k != key(header.id, value.tenant, Some(value.id)) {
            return Err(storage("snapshot database key mismatch"));
        }
        databases.push(value);
    }
    for (k, v) in t {
        let value = decode_relation(&v)?;
        if k != key(header.id, value.tenant, Some(value.table_id)) {
            return Err(storage("snapshot table key mismatch"));
        }
        tables.push(value);
    }
    let catalog = Catalog {
        header,
        accounts,
        databases,
        tables,
    };
    validate(&catalog)?;
    Ok(Some(catalog))
}

/// A write view can see both committed and newly staged snapshot headers.
/// Match the ID as well as the name to handle DROP and CREATE in one writer.
pub(crate) fn staged_in_view(view: &View<'_>, name: &str, id: u64) -> Result<bool> {
    let View::Write(tx, _, _) = view else {
        return Ok(false);
    };
    let headers = tx
        .column_read_snapshot()
        .open_table(SNAPSHOTS)
        .map_err(storage)?;
    let Some(value) = headers.get(name).map_err(storage)? else {
        return Ok(true);
    };
    let bytes = value.value();
    Ok(!bytes.starts_with(b"MSH2") || decode::<Header>(b"MSH2", bytes)?.id != id)
}

/// Name a cluster member. A tenant namespace created without an account record
/// still has to be snapshotted; its label is not an account name.
pub(super) fn labeled_account(
    view: &View<'_>,
    tx: &WriteTransaction,
    tenant: u64,
    resolve: impl Fn(&View<'_>, u64) -> Result<String>,
) -> Result<String> {
    match resolve(view, tenant) {
        Ok(name) => Ok(name),
        Err(error)
            if error.code == 1105
                && error.message == "publication account does not exist"
                && tx
                    .open_table(crate::storage::TENANTS)
                    .map_err(storage)?
                    .get(tenant)
                    .map_err(storage)?
                    .is_some() =>
        {
            Ok(format!("namespace-{tenant}"))
        }
        Err(error) => Err(error),
    }
}

/// Resolve only membership and tenant/database boundaries. Authorization is the caller's responsibility.
pub(crate) fn lookup_relation(
    view: &View<'_>,
    tenant: u64,
    system_admin: bool,
    snapshot: &str,
    relation: &str,
) -> Result<Option<SnapshotRelation>> {
    let Some(catalog) = load(view, snapshot)? else {
        return Ok(None);
    };
    let h = &catalog.header;
    let tenant = if system_admin && tenant == 0 && view.tenant() == 0 && h.scope == Scope::Account {
        h.owner
    } else {
        tenant
    };
    if h.scope != Scope::Cluster && tenant != h.owner {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    let (database, table) = relation
        .split_once('.')
        .ok_or_else(|| storage("invalid qualified snapshot relation"))?;
    if !valid_name(database) || !valid_name(table) {
        return Err(storage("invalid qualified snapshot relation"));
    }
    if matches!(h.scope, Scope::Table | Scope::Database)
        && !catalog
            .databases
            .iter()
            .any(|d| d.tenant == tenant && d.name == database && Some(d.id) == h.target_database_id)
    {
        return Err(Error::unsupported(
            "cross-database snapshot reads are not implemented",
        ));
    }
    let found = catalog
        .tables
        .into_iter()
        .find(|r| r.tenant == tenant && r.database == database && r.table == table)
        .ok_or_else(|| Error::new(1146, "42S02", format!("no such table {relation}")))?;
    Ok(Some(found))
}

/// Bind one validated member to the same frozen row source used by SQL reads.
pub(crate) fn row_binding(
    view: &View<'_>,
    snapshot: &str,
    source: SnapshotRelation,
) -> Result<crate::storage::SnapshotRelation> {
    use crate::storage::SnapshotRows;
    let rows = match source.storage {
        RelationStorage::View(_) => {
            return Err(Error::unsupported(
                "historical view reads are not implemented",
            ));
        }
        RelationStorage::LegacyCopy { relation } => SnapshotRows::Copy {
            tenant: super::INTERNAL_TENANT,
            name: relation,
        },
        RelationStorage::Column { .. } => SnapshotRows::Column {
            tenant: source.tenant,
            table: source.table_id,
            snapshot: source.snapshot_id,
            staged: staged_in_view(view, snapshot, source.snapshot_id)?,
        },
    };
    Ok(crate::storage::SnapshotRelation {
        schema: source.schema,
        source: rows,
    })
}

/// Verify the selected SQL member against the committed frozen root before
/// RESTORE changes any target metadata or allocates new objects.
pub(crate) fn validate_restore_column(
    tx: &WriteTransaction,
    member: &SnapshotRelation,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    let RelationStorage::Column {
        read_seq,
        generation,
        schema_version,
        manifest_digest,
        private_delta_count,
    } = &member.storage
    else {
        return Ok(());
    };
    let view = tx.column_read_snapshot();
    let root = crate::storage::column_catalog::named_root_snapshot(
        view,
        member.tenant,
        member.table_id,
        member.snapshot_id,
    )
    .map_err(storage)?;
    let pinned = crate::storage::column_catalog::load_pinned_catalog_checked(
        crate::storage::column_catalog::NamedSnapshotRead::Committed(view),
        member.tenant,
        member.table_id,
        member.snapshot_id,
        || {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                Err(std::io::Error::other("snapshot restore cancelled"))
            } else {
                Ok(())
            }
        },
        crate::types::MAX_SCAN,
        &mut 0,
    );
    crate::types::check_cancel(cancel)?;
    let (actual_seq, catalog) = pinned.map_err(storage)?;
    if (
        root.read_seq,
        root.pinned.generation,
        catalog.schema.version,
        root.pinned.manifest_digest,
        root.private_row_count,
    ) != (
        *read_seq,
        *generation,
        *schema_version,
        *manifest_digest,
        *private_delta_count,
    ) || actual_seq != *read_seq
    {
        return Err(storage("SQL snapshot member and column root differ"));
    }
    crate::storage::column_catalog::validate_frozen_sql_schema(&catalog.schema, &member.schema)
        .map_err(storage)
}

/// Freeze all selected column tables in identity order, traversing the final
/// private write set once. The transaction owner must abort the statement on error.
type FrozenColumns = BTreeMap<
    (u64, u64),
    (
        u64,
        crate::storage::column_catalog::PinnedGenerationRef,
        u64,
    ),
>;

pub(crate) fn freeze_columns(
    tx: &WriteTransaction,
    snapshot_id: u64,
    tables: &[(u64, String, Schema)],
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<FrozenColumns> {
    use crate::storage::{column_catalog as cat, column_layout, column_mvcc};
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;
    let seq = column_mvcc::gc_watermark(tx.column_read_snapshot())
        .map_err(storage)?
        .unwrap_or(0);
    let mut identities = BTreeMap::new();
    for (tenant, relation, schema) in tables {
        crate::types::check_cancel(cancel)?;
        let table = schema
            .id
            .ok_or_else(|| storage("column snapshot table has no identity"))?;
        if identities
            .insert((*tenant, table), (relation, schema))
            .is_some()
        {
            return Err(storage("duplicate column snapshot table"));
        }
    }
    let mut pins = BTreeMap::new();
    for (&(tenant, table), &(relation, schema)) in &identities {
        crate::types::check_cancel(cancel)?;
        if !cat::has_catalog(tx.column_read_snapshot(), tenant, table).map_err(storage)? {
            let view = View::Write(tx, tenant, None);
            if !view.private_new_column_table(relation, tenant, schema)? {
                return Err(storage(
                    "column snapshot lacks committed table or verified private table",
                ));
            }
        }
        let pin = cat::pin_generation(tx, tenant, table, snapshot_id, seq).map_err(storage)?;
        pins.insert((tenant, table), (seq, pin, 0u64));
    }
    tx.for_each_column_row(|tenant, table, _, row| {
        if cancel.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "snapshot cancelled",
            ));
        }
        let Some((_, _, count)) = pins.get_mut(&(tenant, table)) else {
            return Ok(());
        };
        if let Some(expected) = row.expected {
            let view = column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot())?;
            if let cat::Position::Block { block, offset } =
                column_layout::position(&view, tenant, table, row.row_id, expected)?
            {
                cat::write_frozen_overlay(
                    tx,
                    tenant,
                    table,
                    snapshot_id,
                    cat::FrozenOverlay {
                        block_id: block,
                        offset,
                        row_id: row.row_id,
                    },
                )?;
            }
        }
        cat::write_frozen_row(
            tx,
            tenant,
            table,
            snapshot_id,
            cat::FrozenRow {
                row_id: row.row_id,
                sort_key: row.sort_key,
                row: row.row,
            },
        )?;
        *count = count
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("snapshot private row count overflow"))?;
        Ok(())
    })
    .map_err(|error| {
        if cancel.load(Ordering::Acquire) {
            crate::types::check_cancel(cancel).unwrap_err()
        } else {
            storage(error)
        }
    })?;
    for (&(tenant, table), (read_seq, pin, _)) in &pins {
        crate::types::check_cancel(cancel)?;
        cat::retain_named(
            tx,
            tenant,
            table,
            snapshot_id,
            cat::NamedSnapshotRoot {
                read_seq: *read_seq,
                pinned: pin.clone(),
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .map_err(storage)?;
    }
    Ok(pins)
}

/// Compare the SQL catalog to roots already inspected by the column owner.
/// The caller must reject open if either side contains an unmatched identity.
pub(crate) fn validate_roots(tx: &WriteTransaction, catalogs: &[Catalog]) -> Result<()> {
    use crate::storage::column_catalog as cat;
    let mut expected = BTreeMap::new();
    for catalog in catalogs {
        for table in &catalog.tables {
            if let RelationStorage::Column {
                read_seq,
                generation,
                schema_version,
                manifest_digest,
                private_delta_count,
            } = &table.storage
            {
                let key = (table.tenant, table.table_id, catalog.header.id);
                if expected
                    .insert(
                        key,
                        (
                            *read_seq,
                            *generation,
                            *schema_version,
                            *manifest_digest,
                            *private_delta_count,
                            &table.schema,
                        ),
                    )
                    .is_some()
                {
                    return Err(storage("duplicate SQL column snapshot identity"));
                }
            }
        }
    }
    cat::visit_named_roots(
        tx.column_read_snapshot(),
        |tenant, table, snapshot, root, schema| {
            let expected = expected
                .remove(&(tenant, table, snapshot))
                .ok_or_else(|| std::io::Error::other("column root has no SQL snapshot member"))?;
            if (expected.0, expected.1, expected.2, expected.3, expected.4)
                != (
                    root.read_seq,
                    root.pinned.generation,
                    schema.version,
                    root.pinned.manifest_digest,
                    root.private_row_count,
                )
            {
                return Err(std::io::Error::other(
                    "SQL snapshot member and column root differ",
                ));
            }
            cat::validate_frozen_sql_schema(schema, expected.5)?;
            Ok(())
        },
    )
    .map_err(storage)?;
    if !expected.is_empty() {
        return Err(storage("SQL snapshot member has no column root"));
    }
    Ok(())
}

pub(crate) fn validate_member_keys(tx: &WriteTransaction, catalogs: &[Catalog]) -> Result<()> {
    let ids: BTreeSet<u64> = catalogs.iter().map(|catalog| catalog.header.id).collect();
    for (definition, width) in [(ACCOUNTS, 16usize), (DATABASES, 24), (TABLES, 24)] {
        for entry in tx
            .open_table(definition)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (key, _) = entry.map_err(storage)?;
            let key = key.value();
            if key.len() != width
                || !ids.contains(&u64::from_be_bytes(key[..8].try_into().unwrap()))
            {
                return Err(storage("orphan or malformed snapshot member"));
            }
        }
    }
    for catalog in catalogs {
        for table in &catalog.tables {
            if let RelationStorage::LegacyCopy { relation } = &table.storage {
                let key = crate::storage::tenant_key(super::INTERNAL_TENANT, relation);
                let value = tx
                    .open_table(crate::storage::CATALOG)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .ok_or_else(|| storage("missing snapshot row copy"))?;
                let copy: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
                let database = relation
                    .split_once('.')
                    .ok_or_else(|| storage("invalid snapshot copy relation"))?
                    .0;
                let database_key = crate::storage::tenant_key(super::INTERNAL_TENANT, database);
                let id = crate::object_ids::database_id(tx, &database_key)?;
                let marker = tx
                    .open_table(crate::storage::DATABASES)
                    .map_err(storage)?
                    .get(database_key.as_str())
                    .map_err(storage)?
                    .map(|v| v.value());
                if marker != Some(1)
                    || copy.database_id != Some(id)
                    || copy.id.is_none_or(|id| id <= catalog.header.order)
                {
                    return Err(storage("invalid snapshot row copy identity"));
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: crate::context::EvalContext<'_>,
    access: &super::CatalogAccess,
    name: String,
    target: crate::sql::SnapshotTarget,
    if_not_exists: bool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<crate::types::Reply> {
    use crate::sql::SnapshotTarget;
    use crate::storage::{column_catalog as cat, tenant_key};
    use crate::types::Reply;
    if tx
        .open_table(SNAPSHOTS)
        .map_err(storage)?
        .get(name.as_str())
        .map_err(storage)?
        .is_some()
    {
        return if if_not_exists {
            Ok(Reply::default())
        } else {
            Err(Error::new(20101, "HY000", "snapshot already exists"))
        };
    }
    let (scope, account, database, target_table) = match target {
        SnapshotTarget::Account(name) => (Scope::Account, name, None, None),
        SnapshotTarget::Cluster => (Scope::Cluster, String::new(), None, None),
        SnapshotTarget::Database(db) => (Scope::Database, String::new(), Some(db), None),
        SnapshotTarget::Table { database, table } => {
            (Scope::Table, String::new(), Some(database), Some(table))
        }
    };
    if scope == Scope::Cluster && context.tenant != 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "non-sys account can't create cluster level snapshot",
        ));
    }
    let account = if scope != Scope::Cluster && account.is_empty() {
        (access.account_name)(source_view, context.tenant)?
    } else {
        account
    };
    let owner = if scope == Scope::Cluster || account == "sys" {
        0
    } else {
        (access.account_tenant)(source_view, &account)?.ok_or_else(|| {
            Error::new(
                20101,
                "HY000",
                format!("internal error: account {account} does not exist"),
            )
        })?
    };
    if context.tenant != 0 && owner != context.tenant {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    let tenants = super::source_tenants(
        tx,
        if scope == Scope::Cluster {
            super::Scope::Cluster
        } else {
            super::Scope::Account
        },
        owner,
    )?;
    let mut accounts = Vec::new();
    let mut databases = Vec::new();
    let mut planned = Vec::new();
    let mut target_database_id = None;
    let mut target_table_id = None;
    let include_publications = scope == Scope::Cluster && tx.column_candidate();
    let mut publications: BTreeMap<u64, Vec<Publication>> = BTreeMap::new();
    if include_publications {
        for record in
            pubs::scan_publications(&tx.open_table(pubs::PUBLICATIONS).map_err(storage)?, None)?
        {
            crate::types::check_cancel(cancel)?;
            if record.database == "default" {
                return Err(Error::unsupported(
                    "cluster snapshot of a published default database",
                ));
            }
            publications.entry(record.tenant).or_default().push(record);
        }
    }
    for tenant in tenants {
        let view = View::Write(tx, tenant, None);
        let _access = view.column_access();
        let name = labeled_account(&view, tx, tenant, access.account_name)?;
        let recovery = if matches!(scope, Scope::Account | Scope::Cluster)
            && tenant != 0
            && tx.column_candidate()
            && !name.starts_with("namespace-")
        {
            (access.account_recovery)(tx, tenant, &name)?
        } else {
            None
        };
        accounts.push(Account {
            tenant,
            name,
            recovery,
            publications: include_publications
                .then(|| publications.remove(&tenant).unwrap_or_default()),
        });
        let names = if let Some(db) = &database {
            if view.virtual_system_database(db)? {
                return Err(Error::unsupported(
                    "snapshots of system databases are not implemented",
                ));
            }
            if view.subscription(tenant, db)?.is_some() {
                return Err(Error::unsupported(
                    "snapshots of subscribed databases are not implemented",
                ));
            }
            view.database_exists(db)?;
            vec![db.clone()]
        } else {
            super::source_databases(&view, tenant)?
        };
        for db in names {
            let dbid = crate::object_ids::database_id(tx, &tenant_key(tenant, &db))?;
            if database.as_deref() == Some(db.as_str()) {
                target_database_id = Some(dbid);
            }
            let tables = view.tables(&db)?;
            if let Some(table) = &target_table {
                let relation = format!("{db}.{table}");
                if tenant == context.tenant && source_view.temporary(&relation)?.is_some() {
                    return Err(Error::unsupported(
                        "snapshots of temporary tables are not implemented",
                    ));
                }
                let schema = view.schema(&relation)?;
                target_table_id = schema.id;
            }
            databases.push(Database {
                create_sql: crate::object_ids::database_create_sql(tx, &tenant_key(tenant, &db))?,
                tenant,
                id: dbid,
                name: db.clone(),
            });
            for table in tables {
                let relation = format!("{db}.{table}");
                let schema = view.schema(&relation)?;
                let column = view.column_table(&relation)?.is_some();
                if schema.view
                    && (!tx.column_candidate() || scope == Scope::Table || db == "default")
                    || !schema.foreign_keys.is_empty()
                        && (!column || scope == Scope::Table || db == "default")
                {
                    return Err(Error::unsupported(
                        "snapshot requires complete column database dependencies",
                    ));
                }
                let definition = if schema.view {
                    Some(FrozenView::capture(&view, &db, &table)?)
                } else {
                    None
                };
                planned.push((tenant, dbid, db.clone(), table, schema, column, definition));
            }
        }
    }
    if !publications.is_empty() {
        return Err(storage("unbound cluster publication owner"));
    }

    let order = crate::object_ids::reserve_snapshot_order(tx)?;
    let id = super::next_id(tx)?;
    let column_tables = planned
        .iter()
        .filter(|entry| entry.5)
        .map(|(tenant, _, db, table, schema, _, _)| {
            (*tenant, format!("{db}.{table}"), schema.clone())
        })
        .collect::<Vec<_>>();
    let pins = freeze_columns(tx, id, &column_tables, cancel)?;
    let mut internal = BTreeMap::new();
    let mut tables = Vec::new();
    for (tenant, dbid, db, table, schema, column, definition) in planned {
        crate::types::check_cancel(cancel)?;
        let table_id = schema
            .id
            .ok_or_else(|| storage("snapshot source table has no identity"))?;
        let storage = if let Some(view) = definition {
            RelationStorage::View(view)
        } else if column {
            let (read_seq, pin, private_delta_count) = pins
                .get(&(tenant, table_id))
                .ok_or_else(|| storage("missing frozen column pin"))?;
            RelationStorage::Column {
                read_seq: *read_seq,
                generation: pin.generation,
                schema_version: cat::staged_pin_schema_version(tx, tenant, table_id, pin, &schema)
                    .map_err(storage)?,
                manifest_digest: pin.manifest_digest,
                private_delta_count: *private_delta_count,
            }
        } else {
            let ordinal = internal.len();
            let dbname = internal
                .entry((tenant, dbid))
                .or_insert_with(|| super::internal_database(id, ordinal))
                .clone();
            if tx
                .open_table(crate::storage::DATABASES)
                .map_err(storage)?
                .get(tenant_key(super::INTERNAL_TENANT, &dbname).as_str())
                .map_err(storage)?
                .is_none()
            {
                crate::object_ids::create_database(
                    tx,
                    &tenant_key(super::INTERNAL_TENANT, &dbname),
                )?;
            }
            let relation = format!("{dbname}.{table}");
            let source = View::Write(tx, tenant, None);
            let destination = View::Write(tx, super::INTERNAL_TENANT, None);
            super::clone_table(
                &source,
                &format!("{db}.{table}"),
                &destination,
                &relation,
                tx,
                sequences,
                cancel,
                creator.role,
            )?;
            RelationStorage::LegacyCopy { relation }
        };
        tables.push(SnapshotRelation {
            snapshot_id: id,
            tenant,
            database_id: dbid,
            database: db,
            table_id,
            table,
            auto_increment_next: sequences.next_values(&schema)?,
            schema,
            storage,
        });
    }
    let catalog = Catalog {
        header: Header {
            name,
            id,
            order,
            owner,
            creator: creator.user.map_or_else(String::new, |id| id.to_string()),
            created_time: super::creation_time(context)?,
            scope,
            target_database_id,
            target_table_id,
            account_count: 0,
            database_count: 0,
            table_count: 0,
            digest: [0; 32],
        },
        accounts,
        databases,
        tables,
    };
    write_catalog(tx, catalog)?;
    Ok(Reply::default())
}

pub(super) fn show_record(catalog: Catalog) -> super::Record {
    let h = catalog.header;
    let database = h.target_database_id.and_then(|id| {
        catalog
            .databases
            .iter()
            .find(|db| db.tenant == h.owner && db.id == id)
            .map(|db| db.name.clone())
    });
    let table = h.target_table_id.and_then(|id| {
        catalog
            .tables
            .iter()
            .find(|table| table.tenant == h.owner && table.table_id == id)
            .map(|table| table.table.clone())
    });
    let account_name = if h.scope == Scope::Cluster {
        String::new()
    } else {
        catalog
            .accounts
            .iter()
            .find(|a| a.tenant == h.owner)
            .map_or_else(String::new, |a| a.name.clone())
    };
    super::Record {
        name: h.name,
        id: h.id,
        owner: h.owner,
        scope: match h.scope {
            Scope::Table => super::Scope::Table,
            Scope::Database => super::Scope::Database,
            Scope::Account => super::Scope::Account,
            Scope::Cluster => super::Scope::Cluster,
        },
        databases: Vec::new(),
        created_time: Some(h.created_time),
        account_name,
        database,
        table,
        snapshot_order: Some(h.order),
    }
}

pub(crate) fn drop_catalog(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: crate::context::EvalContext<'_>,
    name: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<bool> {
    use crate::types::check_cancel;
    check_cancel(cancel)?;
    let Some(catalog) = load(view, name)? else {
        return Ok(false);
    };
    let h = &catalog.header;
    if h.scope == Scope::Cluster && context.tenant != 0
        || h.scope != Scope::Cluster && h.owner != context.tenant && context.tenant != 0
    {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    let mut internal = BTreeSet::new();
    for table in &catalog.tables {
        check_cancel(cancel)?;
        match &table.storage {
            RelationStorage::View(_) => {}
            RelationStorage::Column { .. } => crate::storage::column_catalog::release_named(
                tx,
                table.tenant,
                table.table_id,
                h.id,
            )
            .map_err(storage)?,
            RelationStorage::LegacyCopy { relation } => {
                let (database, _) = relation
                    .split_once('.')
                    .ok_or_else(|| storage("invalid snapshot copy relation"))?;
                internal.insert(database.to_string());
            }
        }
    }
    for database in internal {
        check_cancel(cancel)?;
        let start = crate::storage::tenant_key(super::INTERNAL_TENANT, &format!("{database}."));
        let end = crate::storage::tenant_key(super::INTERNAL_TENANT, &format!("{database}/"));
        tx.open_table(crate::storage::ROWS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        crate::indexes::cleanup_range(tx, &start, &end)?;
        tx.open_table(crate::storage::CATALOG)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        let key = crate::storage::tenant_key(super::INTERNAL_TENANT, &database);
        tx.open_table(crate::storage::DATABASES)
            .map_err(storage)?
            .remove(key.as_str())
            .map_err(storage)?;
        crate::object_ids::remove_database(tx, &key)?;
    }
    for definition in [ACCOUNTS, DATABASES, TABLES] {
        let keys = members(view, definition, h.id)?;
        let mut table = tx.open_table(definition).map_err(storage)?;
        for (key, _) in keys {
            check_cancel(cancel)?;
            table.remove(key.as_slice()).map_err(storage)?;
        }
    }
    tx.open_table(SNAPSHOTS)
        .map_err(storage)?
        .remove(name)
        .map_err(storage)?;
    check_cancel(cancel)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::Database as KvDatabase;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn catalog(scope: Scope) -> Catalog {
        let mut accounts = vec![Account {
            tenant: 0,
            name: "sys".into(),
            recovery: None,
            publications: None,
        }];
        if scope == Scope::Cluster {
            accounts.push(Account {
                tenant: 7,
                name: "other".into(),
                recovery: None,
                publications: None,
            });
        }
        let schema: Schema = serde_json::from_str(
            r#"{"fields":[],"id":101,"database_id":102,"primary":[],"sequence":null}"#,
        )
        .unwrap();
        Catalog {
            header: Header {
                name: "saved".into(),
                id: 12,
                order: 200,
                owner: 0,
                creator: "root".into(),
                created_time: "2026-12-03 12:00:00.000000".into(),
                scope,
                target_database_id: matches!(scope, Scope::Table | Scope::Database).then_some(102),
                target_table_id: (scope == Scope::Table).then_some(101),
                account_count: 0,
                database_count: 0,
                table_count: 0,
                digest: [0; 32],
            },
            accounts,
            databases: vec![Database {
                create_sql: None,
                tenant: 0,
                id: 102,
                name: "db".into(),
            }],
            tables: vec![SnapshotRelation {
                snapshot_id: 12,
                tenant: 0,
                database_id: 102,
                database: "db".into(),
                table_id: 101,
                table: "t".into(),
                schema,
                auto_increment_next: BTreeMap::new(),
                storage: RelationStorage::LegacyCopy {
                    relation: "__mors_scd0.t".into(),
                },
            }],
        }
    }

    #[test]
    fn catalog_roundtrip_boundaries_and_corruption() {
        for scope in [
            Scope::Table,
            Scope::Database,
            Scope::Account,
            Scope::Cluster,
        ] {
            let path = std::env::temp_dir().join(format!(
                "mors-v2-catalog-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            {
                let db = KvDatabase::builder().create(&path).unwrap();
                let tx = db.begin_write().unwrap();
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                    .unwrap();
                write_catalog(&tx, catalog(scope)).unwrap();
                let view = View::Write(&tx, 0, None);
                let relation = lookup_relation(&view, 0, false, "saved", "db.t")
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (
                        relation.snapshot_id,
                        relation.database_id,
                        relation.table_id
                    ),
                    (12, 102, 101)
                );
                assert!(lookup_relation(&view, 7, false, "saved", "db.t").is_err());
                assert!(lookup_relation(&view, 0, false, "saved", "other.t").is_err());
                tx.commit().unwrap();
            }
            {
                let db = KvDatabase::builder().open(&path).unwrap();
                let tx = db.begin_write().unwrap();
                let view = View::Write(&tx, 0, None);
                assert_eq!(load(&view, "saved").unwrap().unwrap().header.scope, scope);
                let key = key(12, 0, Some(101));
                let mut table = tx.open_table(TABLES).unwrap();
                let mut value = table.get(key.as_slice()).unwrap().unwrap().value().to_vec();
                let last = value.len() - 1;
                value[last] ^= 1;
                table.insert(key.as_slice(), value.as_slice()).unwrap();
                assert!(load(&view, "saved").is_err());
            }
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn envelope_rejects_truncation_trailing_bytes_and_unknown_version() {
        let bytes = encode(
            b"MSA1",
            &Account {
                tenant: 0,
                name: "sys".into(),
                recovery: None,
                publications: None,
            },
        )
        .unwrap();
        assert!(decode::<Account>(b"MSA1", &bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode::<Account>(b"MSA1", &trailing).is_err());
        let mut version = bytes;
        version[4] = 2;
        assert!(decode::<Account>(b"MSA1", &version).is_err());
        let table = &catalog(Scope::Table).tables[0];
        assert!(decode_relation(&encode(b"MST2", table).unwrap()).is_ok());
        let mut payload = serde_json::to_value(table).unwrap();
        payload["schema"]["unexpected"] = serde_json::json!(true);
        assert!(decode_relation(&encode(b"MST2", &payload).unwrap()).is_err());
    }
}
