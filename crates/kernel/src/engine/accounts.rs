//! Trusted internal account records. These APIs do not authenticate clients.
use super::*;
use crate::kv::{ReadableTableMetadata, TableDefinition};
use serde::{Deserialize, Serialize};

pub(super) const ACCOUNTS: TableDefinition<&str, &[u8]> = TableDefinition::new("accounts_v1");
pub(super) const ADMINS: TableDefinition<&str, &[u8]> = TableDefinition::new("account_admins_v1");
const VALIDATION_IDS: TableDefinition<u64, ()> = TableDefinition::new("account_validation_ids_tmp");
// Accommodates 300 UTF-8 characters plus JSON framing, while rejecting a
// corrupt record before serde allocates an unbounded admin string.
const MAX_ACCOUNT_RECORD: usize = 2048;

// System roles can be the first persisted identity, before any account exists.
pub(super) fn initialize_empty_directory(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(TENANTS).map_err(storage)?;
    tx.open_table(ACCOUNTS).map_err(storage)?;
    tx.open_table(ADMINS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    if format.get("last_account_id").map_err(storage)?.is_none() {
        format.insert("last_account_id", 0).map_err(storage)?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    pub(super) tenant: u64,
    admin: String,
    #[serde(default)]
    pub(super) created_time: Option<String>,
}

fn creation_time() -> Result<String> {
    let now = crate::temporal_conversion::utc_timestamp(std::time::SystemTime::now(), 0)?;
    let Cell::Timestamp(value) =
        crate::timestamp::assignment(now, 0, &crate::time_zone::TimeZone::utc())?
    else {
        unreachable!()
    };
    Ok(value)
}

/// For trusted in-process authentication code only. Never log the verifier.
pub struct InternalAccountIdentity {
    pub tenant: u64,
    pub verifier: [u8; 20],
}

impl Engine {
    /// Persists an internal account and its initial namespace atomically.
    /// The verifier must be a mysql_native_password double-SHA1 digest, computed
    /// by a trusted caller. This does not implement account SQL or authentication.
    pub fn create_internal_account(
        self: &Arc<Self>,
        name: &str,
        admin: &str,
        verifier: [u8; 20],
    ) -> Result<u64> {
        self.create_account(name, admin, verifier, false)
    }

    pub(super) fn create_account(
        self: &Arc<Self>,
        name: &str,
        admin: &str,
        verifier: [u8; 20],
        if_not_exists: bool,
    ) -> Result<u64> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        if !valid_account(name) || !valid_admin(admin) {
            return Err(Error::new(
                1105,
                "HY000",
                "invalid internal account identity",
            ));
        }
        let created_time = creation_time()?;
        let result =
            self.create_internal_account_inner(name, admin, &verifier, if_not_exists, created_time);
        if result.as_ref().is_err_and(|error| error.fatal) {
            self.stopped.store(true, Ordering::Release);
        }
        result
    }

    fn create_internal_account_inner(
        self: &Arc<Self>,
        name: &str,
        admin: &str,
        verifier: &[u8; 20],
        if_not_exists: bool,
        created_time: String,
    ) -> Result<u64> {
        let (tx, _permit) = self.write()?;
        let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
        if let Some(existing) = accounts.get(name).map_err(storage)? {
            if if_not_exists {
                return Ok(decode_account(existing.value())?.tenant);
            }
            return Err(Error::new(1007, "HY000", "internal account already exists"));
        }

        drop(accounts);
        let id;
        {
            super::initialize_format(&tx, crate::storage::FormatFeature::TableMetadata)?;
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let mut tenants = tx.open_table(TENANTS).map_err(storage)?;
            let mut next = format
                .get("last_account_id")
                .map_err(storage)?
                .map(|value| value.value())
                .unwrap_or(0);
            loop {
                next = next
                    .checked_add(1)
                    .ok_or_else(|| Error::resource("account tenant IDs exhausted"))?;
                if tenants.get(next).map_err(storage)?.is_none() {
                    break;
                }
            }
            id = next;
            tenants.insert(id, 1).map_err(storage)?;
            format.insert("last_account_id", id).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|value| value.value())
                .unwrap_or(1);
            format.insert("version", version.max(76)).map_err(storage)?;
        }
        crate::object_ids::create_database(&tx, &tenant_key(id, "default"))?;
        #[cfg(test)]
        checkpoint("namespace")?;

        let record = serde_json::to_vec(&Account {
            tenant: id,
            admin: admin.to_owned(),
            created_time: Some(created_time),
        })
        .map_err(storage)?;
        tx.open_table(ACCOUNTS)
            .map_err(storage)?
            .insert(name, record.as_slice())
            .map_err(storage)?;
        #[cfg(test)]
        checkpoint("account")?;
        tx.open_table(ADMINS)
            .map_err(storage)?
            .insert(tenant_key(id, admin).as_str(), verifier.as_slice())
            .map_err(storage)?;
        #[cfg(test)]
        checkpoint("admin")?;
        #[cfg(test)]
        checkpoint("before_commit")?;
        tx.commit()
            .map_err(|error| storage(format!("account commit outcome unknown: {error}")))?;
        #[cfg(test)]
        checkpoint("after_commit")?;
        Ok(id)
    }

    pub(super) fn drop_account(
        self: &Arc<Self>,
        name: &str,
        if_exists: bool,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if name.eq_ignore_ascii_case("sys") {
            return Err(Error::new(
                1105,
                "HY000",
                "internal error: can not delete the account sys",
            ));
        }
        if !valid_account(name) {
            return Err(Error::new(
                1105,
                "HY000",
                "invalid internal account identity",
            ));
        }
        let (tx, _permit) = self.write()?;
        let account = {
            let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
            match accounts.get(name).map_err(storage)? {
                Some(value) => decode_account(value.value())?,
                None if if_exists => return Ok(()),
                None => {
                    return Err(Error::new(
                        1105,
                        "HY000",
                        format!("internal error: there is no account {name}"),
                    ));
                }
            }
        };
        let start = tenant_key(account.tenant, "");
        tx.history_check_account_drop(account.tenant)
            .map_err(storage)?;
        {
            let view = View::Write(&tx, account.tenant, None);
            let _column_access = view.column_access();
            for database in view.databases()? {
                check_cancel(cancel)?;
                if view.virtual_system_database(&database)?
                    || view.subscription(account.tenant, &database)?.is_some()
                {
                    continue;
                }
                for table in view.tables(&database)? {
                    check_cancel(cancel)?;
                    if let Some((tenant, schema)) =
                        view.column_table(&format!("{database}.{table}"))?
                    {
                        let id = schema
                            .id
                            .ok_or_else(|| storage("missing relation identity"))?;
                        crate::storage::column_catalog::detach(&tx, tenant, id).map_err(storage)?;
                    }
                }
            }
        }
        let end = format!("\x01{:016x}0", account.tenant);
        check_cancel(cancel)?;
        // RocksDB performs range removal within this single transaction. If a
        // later step fails or cancellation arrives, dropping tx rolls it back.
        tx.open_table(ROWS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
        crate::indexes::remove_tenant(&tx, account.tenant, cancel)?;
        #[cfg(test)]
        checkpoint("drop_rows")?;
        tx.open_table(CATALOG)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
        tx.open_table(DATABASES)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        crate::object_ids::remove_database_range(&tx, &start, &end)?;
        check_cancel(cancel)?;
        #[cfg(test)]
        checkpoint("drop_catalog")?;
        crate::ownership::remove_tenant(&tx, account.tenant, cancel)?;
        super::user_locks::remove_tenant(&tx, account.tenant, cancel)?;
        super::roles::delete_tenant(&tx, account.tenant, cancel)?;
        super::privilege_cache::remove_tenant(&tx, account.tenant)?;
        super::protected_databases::remove_tenant(&tx, account.tenant)?;
        super::publication::remove_tenant(&tx, account.tenant)?;
        super::password_policy::remove_tenant(&tx, account.tenant)?;
        super::login_control::remove_tenant(&tx, account.tenant, cancel)?;
        super::password_history::remove_tenant(&tx, account.tenant, cancel)?;
        tx.open_table(ADMINS)
            .map_err(storage)?
            .remove(tenant_key(account.tenant, &account.admin).as_str())
            .map_err(storage)?;
        tx.open_table(ACCOUNTS)
            .map_err(storage)?
            .remove(name)
            .map_err(storage)?;
        tx.open_table(TENANTS)
            .map_err(storage)?
            .remove(account.tenant)
            .map_err(storage)?;
        // v9 permits zero tenant/account records; v7/v8 readers reject it.
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1);
        format.insert("version", version.max(9)).map_err(storage)?;
        drop(format);
        check_cancel(cancel)?;
        #[cfg(test)]
        checkpoint("drop_before_commit")?;
        tx.commit().map_err(|error| {
            storage(format!("account deletion commit outcome unknown: {error}"))
        })?;
        self.query_results.remove_tenant(account.tenant)?;
        self.forget_privilege_cache_global(account.tenant);
        self.forget_protected_databases_global(account.tenant);
        #[cfg(test)]
        checkpoint("drop_after_commit")?;
        Ok(())
    }

    /// Looks up the initial admin only; no password or role is checked here.
    pub fn internal_account_admin(
        &self,
        name: &str,
        admin: &str,
    ) -> Result<Option<InternalAccountIdentity>> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let format = tx.open_table(FORMAT).map_err(storage)?;
        if format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1)
            < 8
        {
            return Ok(None);
        }
        let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
        let Some(value) = accounts.get(name).map_err(storage)? else {
            return Ok(None);
        };
        let account = decode_account(value.value())?;
        if account.admin != admin {
            return Ok(None);
        }
        let admins = tx.open_table(ADMINS).map_err(storage)?;
        let key = tenant_key(account.tenant, admin);
        super::user_locks::check_user(&tx, account.tenant, admin)?;
        let digest = admins
            .get(key.as_str())
            .map_err(storage)?
            .ok_or_else(|| storage("missing internal account admin"))?;
        let verifier = digest
            .value()
            .try_into()
            .map_err(|_| storage("invalid internal account verifier"))?;
        Ok(Some(InternalAccountIdentity {
            tenant: account.tenant,
            verifier,
        }))
    }
}

pub(super) fn account_tenant(tx: &crate::kv::ReadTransaction, name: &str) -> Result<Option<u64>> {
    let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
    accounts
        .get(name)
        .map_err(storage)?
        .map(|value| decode_account(value.value()).map(|account| account.tenant))
        .transpose()
}

fn valid_account(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 300
        && !name.eq_ignore_ascii_case("sys")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn valid_admin(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 300
        && name.trim() == name
        && !name
            .chars()
            .any(|ch| ch.is_control() || ch == ':' || ch == '#')
}

pub(super) fn decode_account(bytes: &[u8]) -> Result<Account> {
    if bytes.len() > MAX_ACCOUNT_RECORD {
        return Err(storage("internal account record exceeds size limit"));
    }
    serde_json::from_slice(bytes).map_err(storage)
}

pub(super) fn validate_directory(tx: &WriteTransaction, version: u64) -> Result<()> {
    let tables: Vec<_> = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect();
    if !tables.iter().any(|name| name == ACCOUNTS.name())
        || !tables.iter().any(|name| name == ADMINS.name())
        || tables.iter().any(|name| name == VALIDATION_IDS.name())
    {
        return Err(storage("missing internal account metadata"));
    }
    let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
    let admins = tx.open_table(ADMINS).map_err(storage)?;
    let tenants = tx.open_table(TENANTS).map_err(storage)?;
    let format = tx.open_table(FORMAT).map_err(storage)?;
    let high_water = format
        .get("last_account_id")
        .map_err(storage)?
        .map(|value| value.value())
        .ok_or_else(|| storage("missing account ID high-water mark"))?;
    // Use the existing transaction as a temporary uniqueness index. Its table
    // is removed before commit; failed validation rolls back the whole transaction.
    let mut ids = tx.open_table(VALIDATION_IDS).map_err(storage)?;
    for item in accounts.iter().map_err(storage)? {
        let (name, data) = item.map_err(storage)?;
        let account = decode_account(data.value())?;
        if !valid_account(name.value())
            || !valid_admin(&account.admin)
            || account.tenant == 0
            || account.tenant > high_water
            || account
                .created_time
                .as_ref()
                .is_some_and(|time| crate::timestamp::primary(time).is_err())
            || ids.insert(account.tenant, ()).map_err(storage)?.is_some()
            || tenants
                .get(account.tenant)
                .map_err(storage)?
                .map(|v| v.value())
                != Some(1)
        {
            return Err(storage("invalid internal account metadata"));
        }
        #[cfg(test)]
        checkpoint("validation_ids")?;
        let key = tenant_key(account.tenant, &account.admin);
        if admins
            .get(key.as_str())
            .map_err(storage)?
            .map(|v| v.value().len())
            != Some(20)
        {
            return Err(storage("invalid internal account admin"));
        }
    }
    if (ids.is_empty().map_err(storage)? && version < 9)
        || admins.len().map_err(storage)? != ids.len().map_err(storage)?
    {
        return Err(storage("invalid internal account admin count"));
    }
    drop(ids);
    tx.delete_table(VALIDATION_IDS).map_err(storage)?;
    #[cfg(test)]
    checkpoint("validation_deleted")?;
    Ok(())
}

// Test-only injection is deliberately absent from released service binaries.
#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_ACCOUNT_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected account initialization failure"));
    }
    if std::env::var("MORS_TEST_ACCOUNT_CRASH").as_deref() == Ok(stage) {
        println!("account-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn fault_child() {
        let path = std::env::var("MORS_TEST_ACCOUNT_PATH").expect("missing parent test fixture");
        let engine = Engine::open(Path::new(&path)).unwrap();
        let result = engine.create_internal_account("test", "admin", [7; 20]);
        if std::env::var("MORS_TEST_ACCOUNT_FAIL").is_ok() {
            assert!(result.is_err());
            assert!(engine.stopped.load(Ordering::Acquire));
        } else {
            panic!("crash checkpoint unexpectedly returned");
        }
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn delete_child() {
        let path =
            std::env::var("MORS_TEST_ACCOUNT_DELETE_PATH").expect("missing parent test fixture");
        let engine = Engine::open(Path::new(&path)).unwrap();
        let result = engine.session().execute("DROP ACCOUNT test", &[], false);
        if std::env::var("MORS_TEST_ACCOUNT_FAIL").is_ok() {
            assert!(result.is_err());
            assert!(engine.stopped.load(Ordering::Acquire));
        } else {
            panic!("deletion crash checkpoint unexpectedly returned");
        }
    }

    #[test]
    fn deletion_failure_and_crash_are_atomic() {
        let exe = std::env::current_exe().unwrap();
        for (mode, stages) in [
            (
                "fail",
                &["drop_rows", "drop_catalog", "drop_before_commit"][..],
            ),
            (
                "crash",
                &[
                    "drop_rows",
                    "drop_catalog",
                    "drop_before_commit",
                    "drop_after_commit",
                ][..],
            ),
        ] {
            for stage in stages {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-delete-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let id = engine
                    .create_internal_account("test", "admin", [7; 20])
                    .unwrap();
                let mut tenant = engine.session_for_tenant(id).unwrap();
                tenant
                    .execute("CREATE TABLE item(id INT PRIMARY KEY)", &[], false)
                    .unwrap();
                tenant
                    .execute("INSERT INTO item VALUES (1)", &[], false)
                    .unwrap();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic'",
                    "GRANT CREATE DATABASE ON ACCOUNT * TO r",
                    "GRANT r TO s",
                    "GRANT s TO u",
                    "GRANT SELECT ON TABLE default.item TO r",
                ] {
                    tenant.execute(statement, &[], false).unwrap();
                }
                drop((tenant, engine));
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::accounts::tests::delete_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_ACCOUNT_DELETE_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_ACCOUNT_FAIL"
                        } else {
                            "MORS_TEST_ACCOUNT_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                if mode == "fail" {
                    assert!(child.wait().unwrap().success());
                } else {
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("account-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("child did not reach {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                }
                let engine = Engine::open(&path).unwrap();
                let found = engine.internal_account_admin("test", "admin").unwrap();
                let committed = mode == "crash" && *stage == "drop_after_commit";
                assert_eq!(found.is_none(), committed);
                if committed {
                    assert!(engine.session_for_tenant(id).is_err());
                    assert!(
                        engine
                            .create_internal_account("test", "admin", [8; 20])
                            .unwrap()
                            > id
                    );
                } else {
                    let mut tenant = engine.session_for_tenant(id).unwrap();
                    assert_eq!(
                        tenant
                            .execute("SELECT id FROM item", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![Cell::Int(1)]]
                    );
                    let identity = engine
                        .internal_account_user("test", "u", Some("s"))
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut member = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        member
                            .execute("SELECT id FROM item", &[], false)
                            .unwrap()
                            .rows,
                        vec![vec![Cell::Int(1)]]
                    );
                    member
                        .execute("CREATE DATABASE inherited", &[], false)
                        .unwrap();
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn validation_child() {
        let path = std::env::var("MORS_TEST_VALIDATION_PATH").expect("missing parent test fixture");
        let result = Engine::open(Path::new(&path));
        if std::env::var("MORS_TEST_ACCOUNT_FAIL").is_ok() {
            assert!(result.is_err());
        } else {
            panic!("validation crash checkpoint unexpectedly returned");
        }
    }

    #[test]
    fn validation_failure_and_crash_do_not_persist_scratch_data() {
        let exe = std::env::current_exe().unwrap();
        for mode in ["fail", "crash"] {
            for stage in ["validation_ids", "validation_deleted"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-validation-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                engine
                    .create_internal_account("test", "admin", [7; 20])
                    .unwrap();
                drop(engine);
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::accounts::tests::validation_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_VALIDATION_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_ACCOUNT_FAIL"
                        } else {
                            "MORS_TEST_ACCOUNT_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                if mode == "fail" {
                    assert!(child.wait().unwrap().success());
                } else {
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("account-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("child did not reach {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                }
                let engine = Engine::open(&path).unwrap();
                let identity = engine
                    .internal_account_admin("test", "admin")
                    .unwrap()
                    .unwrap();
                assert_eq!((identity.tenant, identity.verifier), (1, [7; 20]));
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn failure_and_crash_leave_complete_account_or_none() {
        let exe = std::env::current_exe().unwrap();
        for (mode, stages) in [
            (
                "fail",
                &["namespace", "account", "admin", "before_commit"][..],
            ),
            (
                "crash",
                &[
                    "namespace",
                    "account",
                    "admin",
                    "before_commit",
                    "after_commit",
                ][..],
            ),
        ] {
            for stage in stages {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-fault-{}-{mode}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::accounts::tests::fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_ACCOUNT_PATH", &path)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_ACCOUNT_FAIL"
                        } else {
                            "MORS_TEST_ACCOUNT_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                if mode == "fail" {
                    assert!(child.wait().unwrap().success());
                } else {
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("account-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("child did not reach {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                }
                let engine = Engine::open(&path).unwrap();
                let found = engine.internal_account_admin("test", "admin").unwrap();
                let committed = mode == "crash" && *stage == "after_commit";
                assert_eq!(found.is_some(), committed);
                if let Some(identity) = found {
                    assert_eq!(identity.tenant, 1);
                    assert_eq!(identity.verifier, [7; 20]);
                    assert!(engine.session_for_tenant(1).is_ok());
                } else {
                    assert!(engine.session_for_tenant(1).is_err());
                    assert_eq!(
                        engine
                            .create_internal_account("test", "admin", [7; 20])
                            .unwrap(),
                        1
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
