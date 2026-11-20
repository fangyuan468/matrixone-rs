//! Durable publication facts and read-only subscription resolution.
use super::*;
use crate::types::{Row, Schema};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) use crate::publication_storage::{
    Budget, MAX_RECORD, PUBLICATIONS, Publication, PublicationAccounts, SUBSCRIPTIONS,
    Subscription, VERSION, authorized, publication_key, published_table, status, subscription_key,
    valid_record,
};
use crate::publication_storage::{read_publication, scan_publications, scan_subscriptions};

#[derive(Clone, Debug)]
pub(crate) struct ActiveSubscription {
    pub(crate) subscription: Subscription,
    pub(crate) publication: Publication,
}

pub(crate) struct SubscribedRelation {
    pub(crate) subscription: Subscription,
    pub(crate) table: String,
    pub(crate) schema: Schema,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 64 && !name.contains('\0')
}

fn encode<T: Serialize>(record: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(record).map_err(storage)?;
    if bytes.len() > MAX_RECORD {
        return Err(Error::resource(
            "publication metadata record exceeds 64 KiB",
        ));
    }
    Ok(bytes)
}

fn version(view: &View<'_>) -> Result<u64> {
    view.format_version()
}

pub(crate) fn publication(view: &View<'_>, tenant: u64, name: &str) -> Result<Option<Publication>> {
    if version(view)? < VERSION {
        return Ok(None);
    }
    match view {
        View::Read(tx, _, _) => {
            read_publication(&tx.open_table(PUBLICATIONS).map_err(storage)?, tenant, name)
        }
        View::Write(tx, _, _) => {
            read_publication(&tx.open_table(PUBLICATIONS).map_err(storage)?, tenant, name)
        }
    }
}

pub(crate) fn subscription(
    view: &View<'_>,
    tenant: u64,
    database: &str,
) -> Result<Option<Subscription>> {
    view.subscription(tenant, database)
}

fn publications(view: &View<'_>, tenant: Option<u64>) -> Result<Vec<Publication>> {
    if version(view)? < VERSION {
        return Ok(Vec::new());
    }
    match view {
        View::Read(tx, _, _) => {
            scan_publications(&tx.open_table(PUBLICATIONS).map_err(storage)?, tenant)
        }
        View::Write(tx, _, _) => {
            scan_publications(&tx.open_table(PUBLICATIONS).map_err(storage)?, tenant)
        }
    }
}

fn subscriptions(view: &View<'_>, tenant: Option<u64>) -> Result<Vec<Subscription>> {
    if version(view)? < VERSION {
        return Ok(Vec::new());
    }
    match view {
        View::Read(tx, _, _) => {
            scan_subscriptions(&tx.open_table(SUBSCRIPTIONS).map_err(storage)?, tenant)
        }
        View::Write(tx, _, _) => {
            scan_subscriptions(&tx.open_table(SUBSCRIPTIONS).map_err(storage)?, tenant)
        }
    }
}

fn account_list(view: &View<'_>) -> Result<Vec<(u64, String)>> {
    if version(view)? < 8 {
        return Ok(vec![(0, "sys".into())]);
    }
    macro_rules! collect {
        ($tx:expr) => {{
            let mut accounts = vec![(0, "sys".to_owned())];
            for entry in $tx
                .open_table(accounts::ACCOUNTS)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                let (name, value) = entry.map_err(storage)?;
                let account = accounts::decode_account(value.value())?;
                accounts.push((account.tenant, name.value().to_owned()));
            }
            accounts.sort_by(|left, right| left.0.cmp(&right.0));
            accounts
        }};
    }
    Ok(match view {
        View::Read(tx, _, _) => collect!(tx),
        View::Write(tx, _, _) => collect!(tx),
    })
}

pub(crate) fn account_name(view: &View<'_>, tenant: u64) -> Result<String> {
    account_list(view)?
        .into_iter()
        .find(|(id, _)| *id == tenant)
        .map(|(_, name)| name)
        .ok_or_else(|| Error::new(1105, "HY000", "publication account does not exist"))
}

pub(crate) fn account_tenant(view: &View<'_>, name: &str) -> Result<Option<u64>> {
    if name == "sys" {
        return Ok(Some(0));
    }
    macro_rules! get {
        ($tx:expr) => {
            $tx.open_table(accounts::ACCOUNTS)
                .map_err(storage)?
                .get(name)
                .map_err(storage)?
                .map(|value| accounts::decode_account(value.value()).map(|account| account.tenant))
                .transpose()?
        };
    }
    Ok(match view {
        View::Read(tx, _, _) => get!(tx),
        View::Write(tx, _, _) => get!(tx),
    })
}

pub(crate) fn subscription_for_publication(
    view: &View<'_>,
    sub_tenant: u64,
    pub_tenant: u64,
    pub_name: &str,
) -> Result<Option<Subscription>> {
    Ok(subscriptions(view, Some(sub_tenant))?
        .into_iter()
        .find(|subscription| {
            subscription.pub_tenant == pub_tenant && subscription.pub_name == pub_name
        }))
}

pub(crate) fn active_subscriptions(
    view: &View<'_>,
    requested: u64,
) -> Result<Vec<ActiveSubscription>> {
    let tenant = (requested != 0).then_some(requested);
    let mut active = Vec::new();
    for subscription in subscriptions(view, tenant)? {
        let publication = publication(view, subscription.pub_tenant, &subscription.pub_name)?;
        if status(&subscription, publication.as_ref()) == 0 {
            active.push(ActiveSubscription {
                subscription,
                publication: publication.expect("normal status requires a publication"),
            });
        }
    }
    Ok(active)
}

pub(crate) fn subscription_tables(
    view: &View<'_>,
    tenant: u64,
    database: &str,
) -> Result<Option<Vec<String>>> {
    view.subscription_tables(tenant, database)
}

pub(crate) fn reject_write(view: &View<'_>, tenant: u64, database: &str) -> Result<()> {
    if subscription(view, tenant, database)?.is_some() {
        return Err(Error::new(
            1105,
            "HY000",
            format!("subscription database {database} is read-only"),
        ));
    }
    Ok(())
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(PUBLICATIONS).map_err(storage)?;
    tx.open_table(SUBSCRIPTIONS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let current = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    format
        .insert("version", current.max(VERSION))
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn save_publication(tx: &WriteTransaction, record: &Publication) -> Result<()> {
    let bytes = encode(record)?;
    tx.open_table(PUBLICATIONS)
        .map_err(storage)?
        .insert(
            publication_key(record.tenant, &record.name).as_str(),
            bytes.as_slice(),
        )
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn delete_publication(tx: &WriteTransaction, tenant: u64, name: &str) -> Result<()> {
    tx.open_table(PUBLICATIONS)
        .map_err(storage)?
        .remove(publication_key(tenant, name).as_str())
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn save_subscription(tx: &WriteTransaction, record: &Subscription) -> Result<()> {
    let bytes = encode(record)?;
    tx.open_table(SUBSCRIPTIONS)
        .map_err(storage)?
        .insert(
            subscription_key(record.sub_tenant, &record.sub_name).as_str(),
            bytes.as_slice(),
        )
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    if tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value())
        < VERSION
    {
        return Ok(());
    }
    let publication_keys = {
        let table = tx.open_table(PUBLICATIONS).map_err(storage)?;
        let mut keys = Vec::new();
        for entry in table.iter().map_err(storage)? {
            let (key, value) = entry.map_err(storage)?;
            let record: Publication = valid_record(value.value())?;
            if record.tenant == tenant {
                keys.push(key.value().to_owned());
            }
        }
        keys
    };
    let subscription_keys = {
        let table = tx.open_table(SUBSCRIPTIONS).map_err(storage)?;
        let mut keys = Vec::new();
        for entry in table.iter().map_err(storage)? {
            let (key, value) = entry.map_err(storage)?;
            let record: Subscription = valid_record(value.value())?;
            if record.sub_tenant == tenant {
                keys.push(key.value().to_owned());
            }
        }
        keys
    };
    let mut publications = tx.open_table(PUBLICATIONS).map_err(storage)?;
    for key in publication_keys {
        publications.remove(key.as_str()).map_err(storage)?;
    }
    drop(publications);
    let mut subscriptions = tx.open_table(SUBSCRIPTIONS).map_err(storage)?;
    for key in subscription_keys {
        subscriptions.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

fn database_id(view: &View<'_>, tenant: u64, database: &str) -> Result<Option<u64>> {
    let key = tenant_key(tenant, database);
    macro_rules! get {
        ($tx:expr) => {
            $tx.open_table(crate::storage::DATABASE_IDS)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .map(|value| value.value())
        };
    }
    Ok(match view {
        View::Read(tx, _, _) => get!(tx),
        View::Write(tx, _, _) => get!(tx),
    })
}

pub(crate) fn catalog_publications(view: &View<'_>) -> Result<Vec<(String, Row)>> {
    let requested = match view {
        View::Read(_, tenant, _) | View::Write(_, tenant, _) => *tenant,
    };
    let mut rows = Vec::new();
    for publication in publications(view, (requested != 0).then_some(requested))? {
        let tables = publication.tables.join(",");
        let accounts = match &publication.accounts {
            PublicationAccounts::All => "all".into(),
            PublicationAccounts::Named(accounts) => accounts.join(","),
        };
        rows.push((
            String::new(),
            vec![
                account_id(publication.tenant)?,
                Cell::Text(publication.account.clone()),
                Cell::Text(publication.name.clone()),
                Cell::Text(publication.database.clone()),
                database_id(view, publication.tenant, &publication.database)?
                    .map_or(Cell::Null, Cell::UInt),
                Cell::Int(i64::from(publication.tables == ["*"])),
                Cell::Text(tables),
                Cell::Text(accounts),
                timestamp(&publication.created_time),
                publication
                    .update_time
                    .as_ref()
                    .map_or(Cell::Null, |value| timestamp(value)),
                Cell::Null,
                Cell::Null,
                Cell::Text(publication.comment.clone()),
            ],
        ));
    }
    Ok(rows)
}

pub(crate) fn catalog_subscriptions(view: &View<'_>) -> Result<Vec<(String, Row)>> {
    let requested = match view {
        View::Read(_, tenant, _) | View::Write(_, tenant, _) => *tenant,
    };
    subscription_rows(view, requested, requested == 0, true)
}

fn account_id(tenant: u64) -> Result<Cell> {
    Ok(Cell::Int(i64::from(i32::try_from(tenant).map_err(
        |_| Error::unsupported("tenant ID cannot be represented in the publication catalog"),
    )?)))
}

fn timestamp(value: &str) -> Cell {
    Cell::Timestamp(value.into())
}

pub(crate) fn publication_rows(
    view: &View<'_>,
    requested: u64,
    all_tenants: bool,
) -> Result<Vec<(String, Row)>> {
    let records = publications(view, (!all_tenants).then_some(requested))?;
    let actual = subscriptions(view, None)?;
    let mut rows = Vec::new();
    for publication in records {
        let mut subscribed = actual
            .iter()
            .filter(|subscription| {
                subscription.pub_tenant == publication.tenant
                    && subscription.pub_name == publication.name
                    && status(subscription, Some(&publication)) == 0
            })
            .map(|subscription| subscription.sub_account.clone())
            .collect::<Vec<_>>();
        subscribed.sort();
        subscribed.dedup();
        let accounts = match &publication.accounts {
            PublicationAccounts::All => "*".into(),
            PublicationAccounts::Named(accounts) => accounts.join(","),
        };
        rows.push((
            String::new(),
            vec![
                Cell::Text(publication.name.clone()),
                Cell::Text(publication.database.clone()),
                Cell::Text(publication.tables.join(",")),
                Cell::Text(accounts),
                Cell::Text(subscribed.join(",")),
                timestamp(&publication.created_time),
                publication
                    .update_time
                    .as_ref()
                    .map_or(Cell::Null, |value| timestamp(value)),
                Cell::Text(publication.comment.clone()),
            ],
        ));
    }
    Ok(rows)
}

struct SubscriptionFact {
    subscription: Option<Subscription>,
    publication: Option<Publication>,
    pub_tenant: u64,
    pub_account: String,
    pub_name: String,
    sub_tenant: u64,
    sub_account: String,
}

fn subscription_facts(
    view: &View<'_>,
    requested: u64,
    all_tenants: bool,
) -> Result<Vec<SubscriptionFact>> {
    let accounts = account_list(view)?
        .into_iter()
        .filter(|(tenant, _)| all_tenants || *tenant == requested)
        .collect::<Vec<_>>();
    let publications = publications(view, None)?;
    let actual = subscriptions(view, (!all_tenants).then_some(requested))?;
    let mut budget = Budget::default();
    let by_publication = publications
        .iter()
        .map(|publication| ((publication.tenant, publication.name.clone()), publication))
        .collect::<BTreeMap<_, _>>();
    let mut facts = Vec::new();
    let mut bound = BTreeSet::new();
    for subscription in actual {
        budget.charge(
            subscription.sub_name.len()
                + subscription.sub_account.len()
                + subscription.pub_account.len()
                + subscription.pub_name.len()
                + 64,
        )?;
        let publication = by_publication
            .get(&(subscription.pub_tenant, subscription.pub_name.clone()))
            .cloned()
            .cloned();
        if publication.is_some() {
            bound.insert((
                subscription.pub_tenant,
                subscription.pub_name.clone(),
                subscription.sub_tenant,
            ));
        }
        facts.push(SubscriptionFact {
            pub_tenant: subscription.pub_tenant,
            pub_account: subscription.pub_account.clone(),
            pub_name: subscription.pub_name.clone(),
            sub_tenant: subscription.sub_tenant,
            sub_account: subscription.sub_account.clone(),
            subscription: Some(subscription),
            publication,
        });
    }
    for publication in publications {
        for (tenant, account) in &accounts {
            if *tenant == publication.tenant
                || !authorized(&publication, account)
                || bound.contains(&(publication.tenant, publication.name.clone(), *tenant))
            {
                continue;
            }
            budget.charge(
                publication.name.len()
                    + publication.account.len()
                    + publication.database.len()
                    + publication.tables.iter().map(String::len).sum::<usize>()
                    + account.len()
                    + 64,
            )?;
            facts.push(SubscriptionFact {
                publication: Some(publication.clone()),
                pub_tenant: publication.tenant,
                pub_account: publication.account.clone(),
                pub_name: publication.name.clone(),
                sub_tenant: *tenant,
                sub_account: account.clone(),
                subscription: None,
            });
        }
    }
    facts.sort_by(|left, right| {
        (&left.pub_name, left.sub_tenant, &left.pub_account).cmp(&(
            &right.pub_name,
            right.sub_tenant,
            &right.pub_account,
        ))
    });
    Ok(facts)
}

pub(crate) fn subscription_rows(
    view: &View<'_>,
    requested: u64,
    all_tenants: bool,
    catalog: bool,
) -> Result<Vec<(String, Row)>> {
    let mut rows = Vec::new();
    for fact in subscription_facts(view, requested, all_tenants)? {
        let state = fact.subscription.as_ref().map_or(0, |subscription| {
            status(subscription, fact.publication.as_ref())
        });
        let normal = state == 0;
        let sub_name = fact.subscription.as_ref().map(|value| &value.sub_name);
        let sub_time = fact.subscription.as_ref().map(|value| &value.sub_time);
        let publication = fact.publication.as_ref();
        let database = publication.map_or("", |value| value.database.as_str());
        let tables = publication.map_or_else(String::new, |value| value.tables.join(","));
        let comment = publication.map_or("", |value| value.comment.as_str());
        let pub_time =
            publication.map(|value| value.update_time.as_ref().unwrap_or(&value.created_time));
        if catalog {
            rows.push((
                String::new(),
                vec![
                    account_id(fact.sub_tenant)?,
                    Cell::Text(fact.sub_account),
                    sub_name.map_or(Cell::Null, |value| Cell::Text(value.clone())),
                    sub_time.map_or(Cell::Null, |value| timestamp(value)),
                    account_id(fact.pub_tenant)?,
                    Cell::Text(fact.pub_account),
                    Cell::Text(fact.pub_name),
                    Cell::Text(database.into()),
                    Cell::Text(tables),
                    pub_time.map_or(Cell::Null, |value| timestamp(value)),
                    Cell::Text(comment.into()),
                    Cell::Int(state),
                ],
            ));
        } else {
            rows.push((
                String::new(),
                vec![
                    Cell::Text(fact.pub_name),
                    Cell::Text(fact.pub_account),
                    if normal {
                        Cell::Text(database.into())
                    } else {
                        Cell::Null
                    },
                    if normal {
                        Cell::Text(tables)
                    } else {
                        Cell::Null
                    },
                    if normal {
                        Cell::Text(comment.into())
                    } else {
                        Cell::Null
                    },
                    if normal {
                        pub_time.map_or(Cell::Null, |value| timestamp(value))
                    } else {
                        Cell::Null
                    },
                    sub_name.map_or(Cell::Null, |value| Cell::Text(value.clone())),
                    sub_time.map_or(Cell::Null, |value| timestamp(value)),
                    Cell::Int(state),
                ],
            ));
        }
    }
    Ok(rows)
}

pub(crate) fn validate(tx: &WriteTransaction, version: u64) -> Result<()> {
    let tables = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect::<BTreeSet<_>>();
    let present = tables.contains(PUBLICATIONS.name()) && tables.contains(SUBSCRIPTIONS.name());
    if present != (version >= VERSION)
        || tables.contains(PUBLICATIONS.name()) != tables.contains(SUBSCRIPTIONS.name())
    {
        return Err(storage("invalid publication metadata version"));
    }
    if !present {
        return Ok(());
    }
    let publications = tx.open_table(PUBLICATIONS).map_err(storage)?;
    let mut publication_keys = BTreeSet::new();
    for entry in publications.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let record: Publication = valid_record(value.value())?;
        if key.value() != publication_key(record.tenant, &record.name)
            || !valid_name(&record.name)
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
            || matches!(&record.accounts, PublicationAccounts::Named(accounts) if accounts.iter().any(|account| !valid_name(account)))
            || !publication_keys.insert(key.value().to_owned())
        {
            return Err(storage("invalid publication metadata"));
        }
    }
    let subscriptions = tx.open_table(SUBSCRIPTIONS).map_err(storage)?;
    let mut subscription_keys = BTreeSet::new();
    for entry in subscriptions.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let record: Subscription = valid_record(value.value())?;
        if key.value() != subscription_key(record.sub_tenant, &record.sub_name)
            || record.sub_tenant == record.pub_tenant
            || !valid_name(&record.sub_account)
            || !valid_name(&record.sub_name)
            || !valid_name(&record.pub_account)
            || !valid_name(&record.pub_name)
            || crate::timestamp::primary(&record.sub_time).is_err()
            || !subscription_keys.insert(key.value().to_owned())
        {
            return Err(storage("invalid subscription metadata"));
        }
    }
    Ok(())
}

pub(crate) fn subscribed_schema(
    view: &View<'_>,
    active: &ActiveSubscription,
    table: &str,
) -> Result<Schema> {
    if !published_table(&active.publication, table) {
        return Err(Error::new(
            1146,
            "42S02",
            format!("no such table {}.{}", active.subscription.sub_name, table),
        ));
    }
    let name = format!("{}.{}", active.publication.database, table);
    match view {
        View::Read(tx, _, _) => View::Read(tx, active.publication.tenant, None).schema(&name),
        View::Write(tx, _, _) => View::Write(tx, active.publication.tenant, None).schema(&name),
    }
}

pub(crate) fn for_each_subscribed_relation(
    view: &View<'_>,
    requested: u64,
    all_tenants: bool,
    emit: &mut dyn FnMut(SubscribedRelation) -> Result<()>,
) -> Result<()> {
    for active in active_subscriptions(view, requested)? {
        if !all_tenants && active.subscription.sub_tenant != requested {
            continue;
        }
        let tables = subscription_tables(
            view,
            active.subscription.sub_tenant,
            &active.subscription.sub_name,
        )?
        .expect("active subscription must resolve its table list");
        for table in tables {
            let schema = subscribed_schema(view, &active, &table)?;
            emit(SubscribedRelation {
                subscription: active.subscription.clone(),
                table,
                schema,
            })?;
        }
    }
    Ok(())
}
