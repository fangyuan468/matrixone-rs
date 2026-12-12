//! Tenant global settings and bounded, snapshot-scoped SELECT authorization cache.
use super::*;
use crate::kv::ReadableTable;

const PREFIX: &str = "privilege_cache/";
const END: &str = "privilege_cache0";

#[derive(PartialEq, Eq)]
pub(super) struct CachedSelect {
    pub epoch: u64,
    pub role: u64,
    pub secondary: bool,
    pub database: String,
    pub query: String,
}

fn key(tenant: u64) -> String {
    format!("{PREFIX}{tenant:016x}")
}

pub(super) fn load(tx: &WriteTransaction, version: u64) -> Result<BTreeMap<u64, bool>> {
    let format = tx.open_table(FORMAT).map_err(storage)?;
    let mut settings = BTreeMap::new();
    for item in format.range(PREFIX..END).map_err(storage)? {
        let (key, value) = item.map_err(storage)?;
        let suffix = key.value().strip_prefix(PREFIX).unwrap();
        let tenant = u64::from_str_radix(suffix, 16)
            .map_err(|_| storage("invalid privilege cache tenant"))?;
        let value = value.value();
        if version < 23 || suffix.len() != 16 || key.value() != self::key(tenant) || value > 1 {
            return Err(storage("invalid privilege cache setting"));
        }
        if tenant != 0
            && tx
                .open_table(TENANTS)
                .map_err(storage)?
                .get(tenant)
                .map_err(storage)?
                .map(|v| v.value())
                != Some(1)
        {
            return Err(storage("privilege cache setting has unknown tenant"));
        }
        settings.insert(tenant, value != 0);
    }
    Ok(settings)
}

impl Engine {
    pub(super) fn privilege_cache_global(&self, tenant: u64) -> bool {
        self.privilege_cache_globals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tenant)
            .copied()
            .unwrap_or(true)
    }

    pub(super) fn set_privilege_cache_global(
        self: &Arc<Self>,
        tenant: u64,
        enabled: bool,
    ) -> Result<()> {
        let mut settings = self
            .privilege_cache_globals
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, _permit) = self.write()?;
        View::Write(&tx, tenant, None).check_tenant()?;
        roles::prepare_privilege_cache_format(&tx)?;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            format
                .insert(key(tenant).as_str(), u64::from(enabled))
                .map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            format.insert("version", version.max(23)).map_err(storage)?;
        }
        #[cfg(test)]
        checkpoint("before_commit")?;
        tx.commit().map_err(|e| {
            storage(format!(
                "privilege cache setting commit outcome unknown: {e}"
            ))
        })?;
        #[cfg(test)]
        checkpoint("after_commit")?;
        settings.insert(tenant, enabled);
        Ok(())
    }

    pub(super) fn forget_privilege_cache_global(&self, tenant: u64) {
        self.privilege_cache_globals
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&tenant);
    }
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    tx.open_table(FORMAT)
        .map_err(storage)?
        .remove(key(tenant).as_str())
        .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_CACHE_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected privilege cache setting failure"));
    }
    if std::env::var("MORS_TEST_CACHE_CRASH").as_deref() == Ok(stage) {
        println!("cache-checkpoint:{stage}");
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
        time::{Duration, Instant},
    };

    fn path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mors-cache-{}-{name}", std::process::id()))
    }

    fn sql(session: &mut Session, text: &str) -> Reply {
        session
            .execute(text, &[], false)
            .unwrap_or_else(|e| panic!("{text}: {e:?}"))
    }

    #[test]
    fn cache_hit_disable_writer_and_revoke_use_the_correct_snapshot() {
        let path = path("authorization");
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for text in [
            "CREATE ROLE r,s",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "GRANT s TO u",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "INSERT INTO d.t VALUES (7)",
            "GRANT SELECT ON TABLE d.t TO r",
        ] {
            sql(&mut admin, text);
        }
        let identity = engine
            .internal_account_user("sys", "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        sql(&mut user, "SELECT a FROM d.t");
        assert!(user.privilege_cache.borrow().is_some());
        sql(&mut user, "SELECT a FROM d.t");
        assert_eq!(user.privilege_cache_hits.get(), 1);
        sql(&mut user, "SET ROLE s");
        assert_eq!(
            user.execute("SELECT a FROM d.t", &[], false)
                .unwrap_err()
                .code,
            20101
        );
        sql(&mut user, "SET ROLE r");
        sql(&mut user, "SET SESSION enable_privilege_cache = off");
        assert!(user.privilege_cache.borrow().is_none());
        sql(&mut user, "SELECT a FROM d.t");
        sql(&mut user, "SELECT a FROM d.t");
        assert_eq!(user.privilege_cache_hits.get(), 1);
        sql(&mut user, "SET SESSION enable_privilege_cache = on");
        sql(&mut user, "SELECT a FROM d.t");
        let (tx, permit) = engine.write().unwrap();
        sql(&mut user, "SELECT a FROM d.t");
        assert_eq!(
            user.privilege_cache_hits.get(),
            1,
            "a concurrent writer must bypass cache"
        );
        drop(tx);
        drop(permit);
        sql(&mut user, "SELECT a FROM d.t");
        sql(&mut user, "SELECT a FROM d.t");
        assert_eq!(user.privilege_cache_hits.get(), 2);
        sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM r");
        assert_eq!(
            user.execute("SELECT a FROM d.t", &[], false)
                .unwrap_err()
                .code,
            20101
        );
        drop((user, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn cache_fault_child() {
        let path = std::env::var("MORS_TEST_CACHE_PATH").expect("missing parent test fixture");
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let mut session = engine.session();
        assert!(
            session
                .execute("SET GLOBAL enable_privilege_cache = off", &[], false)
                .is_err()
        );
    }

    #[test]
    fn global_setting_survives_failure_and_process_crash_atomically() {
        for stage in ["before_commit", "after_commit"] {
            for crash in [false, true] {
                let path = path(&format!("{stage}-{crash}"));
                let engine = Engine::open(&path).unwrap();
                drop(engine);
                let log = path.join("child.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::privilege_cache::tests::cache_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_CACHE_PATH", &path)
                    .env(
                        if crash {
                            "MORS_TEST_CACHE_CRASH"
                        } else {
                            "MORS_TEST_CACHE_FAIL"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                if crash {
                    loop {
                        if fs::read_to_string(&log)
                            .unwrap()
                            .contains(&format!("cache-checkpoint:{stage}"))
                        {
                            break;
                        }
                        assert!(
                            child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                            "checkpoint not reached"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                assert_eq!(
                    sql(&mut session, "SELECT @@global.enable_privilege_cache").rows,
                    vec![vec![Cell::Int(i64::from(stage == "before_commit"))]]
                );
                drop((session, engine));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
