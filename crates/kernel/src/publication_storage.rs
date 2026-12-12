//! Subscription facts needed by the storage read path, without engine dependencies.
use crate::keys::tenant_key;
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::types::{Error, MAX_REQUEST, MAX_SCAN, Result, storage};
use serde::{Deserialize, Serialize};

pub(crate) const VERSION: u64 = 75;
pub(crate) const MAX_RECORD: usize = MAX_REQUEST;
pub(crate) const PUBLICATIONS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("publications_v1");
pub(crate) const SUBSCRIPTIONS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("publication_subscriptions_v1");

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) enum PublicationAccounts {
    All,
    Named(Vec<String>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub(crate) tenant: u64,
    pub(crate) account: String,
    pub(crate) name: String,
    pub(crate) database: String,
    pub(crate) tables: Vec<String>,
    pub(crate) accounts: PublicationAccounts,
    pub(crate) comment: String,
    pub(crate) created_time: String,
    pub(crate) update_time: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Subscription {
    pub(crate) sub_tenant: u64,
    pub(crate) sub_account: String,
    pub(crate) sub_name: String,
    pub(crate) sub_time: String,
    pub(crate) pub_tenant: u64,
    pub(crate) pub_account: String,
    pub(crate) pub_name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedRelation {
    pub(crate) tenant: u64,
    pub(crate) name: String,
}

const MAX_FACTS: usize = 100_000;

#[derive(Default)]
pub(crate) struct Budget {
    bytes: usize,
    rows: usize,
}

impl Budget {
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        self.rows = self.rows.saturating_add(1);
        if self.bytes > MAX_SCAN || self.rows > MAX_FACTS {
            return Err(Error::resource(
                "publication catalog scan exceeds local-alpha budget",
            ));
        }
        Ok(())
    }
}

pub(crate) fn check_record_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_RECORD {
        return Err(storage("publication metadata record exceeds size limit"));
    }
    Ok(())
}

pub(crate) fn valid_record<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T> {
    check_record_size(bytes)?;
    serde_json::from_slice(bytes).map_err(storage)
}

pub(crate) fn publication_key(tenant: u64, name: &str) -> String {
    tenant_key(tenant, name)
}

pub(crate) fn subscription_key(tenant: u64, name: &str) -> String {
    tenant_key(tenant, name)
}

pub(crate) fn read_publication(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    name: &str,
) -> Result<Option<Publication>> {
    table
        .get(publication_key(tenant, name).as_str())
        .map_err(storage)?
        .map(|value| valid_record(value.value()))
        .transpose()
}

pub(crate) fn read_subscription(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    name: &str,
) -> Result<Option<Subscription>> {
    table
        .get(subscription_key(tenant, name).as_str())
        .map_err(storage)?
        .map(|value| valid_record(value.value()))
        .transpose()
}

pub(crate) fn scan_publications(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: Option<u64>,
) -> Result<Vec<Publication>> {
    let mut budget = Budget::default();
    let mut records = Vec::new();
    for entry in table.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        let record: Publication = valid_record(value.value())?;
        if key.value() != publication_key(record.tenant, &record.name) {
            return Err(storage("invalid publication key"));
        }
        if tenant.is_none_or(|tenant| tenant == record.tenant) {
            records.push(record);
        }
    }
    records.sort_by(|left, right| (left.tenant, &left.name).cmp(&(right.tenant, &right.name)));
    Ok(records)
}

pub(crate) fn scan_subscriptions(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: Option<u64>,
) -> Result<Vec<Subscription>> {
    let mut budget = Budget::default();
    let mut records = Vec::new();
    for entry in table.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        budget.charge(key.value().len().saturating_add(value.value().len()))?;
        let record: Subscription = valid_record(value.value())?;
        if key.value() != subscription_key(record.sub_tenant, &record.sub_name) {
            return Err(storage("invalid subscription key"));
        }
        if tenant.is_none_or(|tenant| tenant == record.sub_tenant) {
            records.push(record);
        }
    }
    records.sort_by(|left, right| {
        (left.sub_tenant, &left.sub_name).cmp(&(right.sub_tenant, &right.sub_name))
    });
    Ok(records)
}

impl Publication {
    pub(crate) fn valid_metadata(&self) -> bool {
        let valid_name =
            |name: &str| !name.is_empty() && name.chars().count() <= 64 && !name.contains('\0');
        let record = self;
        !(!valid_name(&record.name)
            || !valid_name(&record.account)
            || !valid_name(&record.database)
            || record.tables.is_empty()
            || record.tables.iter().any(|table| !valid_name(table))
            || record.tables.iter().filter(|table| *table == "*").count() > 0
                && record.tables.len() != 1
            || record.comment.len() > MAX_REQUEST
            || crate::timestamp::primary(&record.created_time).is_err()
            || record
                .update_time
                .as_ref()
                .is_some_and(|time| crate::timestamp::primary(time).is_err())
            || matches!(&record.accounts, PublicationAccounts::Named(accounts) if accounts.iter().any(|account| !valid_name(account))))
    }
}

pub(crate) fn authorized(publication: &Publication, account: &str) -> bool {
    match &publication.accounts {
        PublicationAccounts::All => true,
        PublicationAccounts::Named(accounts) => accounts.iter().any(|item| item == account),
    }
}

pub(crate) fn status(subscription: &Subscription, publication: Option<&Publication>) -> i64 {
    match publication {
        None => 2,
        Some(publication)
            if publication.tenant == subscription.pub_tenant
                && publication.account == subscription.pub_account
                && authorized(publication, &subscription.sub_account) =>
        {
            0
        }
        Some(_) => 1,
    }
}

pub(crate) fn published_table(publication: &Publication, table: &str) -> bool {
    publication.tables.iter().any(|item| item == "*")
        || publication
            .tables
            .iter()
            .any(|item| crate::schema::name_eq(item, table))
}

pub(crate) fn check_drop_database(
    publications: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    database: &str,
) -> Result<()> {
    if scan_publications(publications, Some(tenant))?
        .iter()
        .any(|publication| publication.database == database)
    {
        return Err(Error::new(
            1105,
            "HY000",
            format!("database {database} is published"),
        ));
    }
    Ok(())
}

pub(crate) fn remove_subscription(
    tx: &WriteTransaction,
    version: u64,
    tenant: u64,
    name: &str,
) -> Result<()> {
    if version >= VERSION {
        tx.open_table(SUBSCRIPTIONS)
            .map_err(storage)?
            .remove(subscription_key(tenant, name).as_str())
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn read_active_publication(
    subscriptions: &impl ReadableTable<&'static str, &'static [u8]>,
    publications: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    database: &str,
) -> Result<Option<Publication>> {
    let Some(subscription) = read_subscription(subscriptions, tenant, database)? else {
        return Ok(None);
    };
    let publication = read_publication(
        publications,
        subscription.pub_tenant,
        &subscription.pub_name,
    )?;
    check_active_publication(&subscription, publication, database)
}

fn check_active_publication(
    subscription: &Subscription,
    publication: Option<Publication>,
    database: &str,
) -> Result<Option<Publication>> {
    if status(subscription, publication.as_ref()) != 0 {
        return Err(Error::new(
            1105,
            "HY000",
            format!("subscription database {database} is not available"),
        ));
    }
    Ok(publication)
}

pub(crate) fn resolve_relation(
    subscriptions: &impl ReadableTable<&'static str, &'static [u8]>,
    publications: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
    name: &str,
) -> Result<Option<ResolvedRelation>> {
    resolve_relation_with(
        tenant,
        name,
        |tenant, database| read_subscription(subscriptions, tenant, database),
        |tenant, name| read_publication(publications, tenant, name),
    )
}

pub(crate) fn resolve_relation_with(
    tenant: u64,
    name: &str,
    mut subscription: impl FnMut(u64, &str) -> Result<Option<Subscription>>,
    mut publication: impl FnMut(u64, &str) -> Result<Option<Publication>>,
) -> Result<Option<ResolvedRelation>> {
    let Some((database, table)) = name.split_once('.') else {
        return Ok(None);
    };
    let Some(subscription) = subscription(tenant, database)? else {
        return Ok(None);
    };
    let publication = publication(subscription.pub_tenant, &subscription.pub_name)?;
    let publication = check_active_publication(&subscription, publication, database)?
        .expect("active subscription has a publication");
    if !published_table(&publication, table) {
        return Err(Error::new(1146, "42S02", format!("no such table {name}")));
    }
    Ok(Some(ResolvedRelation {
        tenant: publication.tenant,
        name: format!("{}.{}", publication.database, table),
    }))
}
