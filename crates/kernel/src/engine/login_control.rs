//! Durable login failures for the trusted MySQL handshake.
use super::*;
use crate::kv::{ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const ATTEMPTS: TableDefinition<&str, &[u8]> = TableDefinition::new("login_attempts_v1");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthAttempt {
    pub tenant: u64,
    pub user: String,
    pub user_id: u64,
    pub bootstrap: bool,
    pub verifier: [u8; 20],
    pub matched: bool,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub(super) attempts: u64,
    pub(super) locked_at: u64,
}

fn key(tenant: u64, user: &str, bootstrap: bool) -> String {
    if bootstrap {
        user_locks::BOOTSTRAP.to_owned()
    } else {
        user_locks::user_key(tenant, user)
    }
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(ATTEMPTS).map_err(storage)?;
    Ok(())
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

pub(super) fn remove_user(
    tx: &WriteTransaction,
    version: u64,
    tenant: u64,
    user: &str,
    bootstrap: bool,
) -> Result<()> {
    if version >= 37 {
        tx.open_table(ATTEMPTS)
            .map_err(storage)?
            .remove(key(tenant, user, bootstrap).as_str())
            .map_err(storage)?;
    }
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    if version(tx)? >= 37 {
        let start = format!("u{tenant:016x}/");
        let end = format!("u{tenant:016x}0");
        tx.open_table(ATTEMPTS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    Ok(())
}

pub(super) fn decode_state(bytes: &[u8]) -> Result<State> {
    if bytes.len() > 128 {
        return Err(storage("invalid login attempt metadata"));
    }
    let state: State = serde_json::from_slice(bytes).map_err(storage)?;
    if state.attempts == 0 || state.attempts > u32::MAX as u64 {
        return Err(storage("invalid login attempt metadata"));
    }
    Ok(state)
}

pub(super) fn validate(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == ATTEMPTS.name());
    if present != (version >= 37) {
        return Err(storage("missing or unexpected login attempt metadata"));
    }
    if !present {
        return Ok(());
    }
    let attempts = tx.open_table(ATTEMPTS).map_err(storage)?;
    let users = tx.open_table(roles::USERS).map_err(storage)?;
    let admins = tx.open_table(accounts::ADMINS).map_err(storage)?;
    for item in attempts.iter().map_err(storage)? {
        let (stored, value) = item.map_err(storage)?;
        decode_state(value.value())?;
        let stored = stored.value();
        if stored == user_locks::BOOTSTRAP {
            if !bootstrap::initialized(tx)? {
                return Err(storage("orphan bootstrap login attempts"));
            }
            continue;
        }
        let bytes = stored.as_bytes();
        if bytes.len() < 19
            || bytes[0] != b'u'
            || bytes[17] != b'/'
            || !bytes[1..17].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(storage("invalid login attempt key"));
        }
        let tenant = u64::from_str_radix(&stored[1..17], 16).map_err(storage)?;
        let user = &stored[18..];
        if user.is_empty() || key(tenant, user, false) != stored {
            return Err(storage("invalid login attempt key"));
        }
        let identity = tenant_key(tenant, user);
        if users.get(identity.as_str()).map_err(storage)?.is_none()
            && admins.get(identity.as_str()).map_err(storage)?.is_none()
        {
            return Err(storage("orphan login attempts"));
        }
    }
    Ok(())
}

fn denied() -> Error {
    Error::new(1045, "28000", "authentication identity changed")
}

fn inspect(
    view: &View<'_>,
    attempt: &AuthAttempt,
) -> Result<(crate::password_policy::Policy, State)> {
    view.check_tenant()?;
    macro_rules! read {
        ($tx:expr) => {{
            let format = $tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            let identity = tenant_key(attempt.tenant, &attempt.user);
            let valid = if attempt.bootstrap {
                if attempt.tenant != 0 || attempt.user_id != 0 || version < 17 {
                    false
                } else {
                    let table = $tx.open_table(bootstrap::BOOTSTRAP).map_err(storage)?;
                    table
                        .get("name")
                        .map_err(storage)?
                        .is_some_and(|v| v.value() == attempt.user.as_bytes())
                        && table
                            .get("verifier")
                            .map_err(storage)?
                            .is_some_and(|v| v.value() == attempt.verifier)
                }
            } else if attempt.user_id == 0 {
                if attempt.tenant == 0 || version < 8 {
                    false
                } else {
                    $tx.open_table(accounts::ADMINS)
                        .map_err(storage)?
                        .get(identity.as_str())
                        .map_err(storage)?
                        .is_some_and(|v| v.value() == attempt.verifier)
                }
            } else if version < 10 {
                false
            } else {
                let table = $tx.open_table(roles::USERS).map_err(storage)?;
                match table.get(identity.as_str()).map_err(storage)? {
                    Some(v) => {
                        let user: roles::User =
                            serde_json::from_slice(v.value()).map_err(storage)?;
                        user.id == attempt.user_id && user.verifier == attempt.verifier
                    }
                    None => false,
                }
            };
            if !valid {
                return Err(denied());
            }
            let key = key(attempt.tenant, &attempt.user, attempt.bootstrap);
            if version >= 31
                && $tx
                    .open_table(user_locks::LOCKS)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .is_some()
            {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: user is locked, please ask the administrator to unlock",
                ));
            }
            let state = if version >= 37 {
                $tx.open_table(ATTEMPTS)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .map(|v| decode_state(v.value()))
                    .transpose()?
                    .unwrap_or_default()
            } else {
                State::default()
            };
            state
        }};
    }
    let state = match view {
        View::Read(tx, _, _) => read!(tx),
        View::Write(tx, _, _) => read!(tx),
    };
    Ok((password_policy::read(view)?, state))
}

fn time_ms() -> Result<u64> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(storage)?
        .as_millis();
    u64::try_from(ms).map_err(storage)
}

fn locked(state: State, delay: u64, now: u64) -> bool {
    state.locked_at != 0 && state.locked_at.saturating_mul(1000).saturating_add(delay) > now
}

impl Engine {
    /// Called only by the trusted gateway after password comparison, never by SQL clients.
    pub fn record_auth_attempt(self: &Arc<Self>, attempt: &AuthAttempt) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let result = self.record_auth_attempt_inner(attempt);
        if result.as_ref().is_err_and(|e| e.fatal) {
            self.stopped.store(true, Ordering::Release);
        }
        result
    }

    fn record_auth_attempt_inner(self: &Arc<Self>, attempt: &AuthAttempt) -> Result<()> {
        let tx = self.db.begin_read().map_err(storage)?;
        let (policy, state) = inspect(&View::Read(&tx, attempt.tenant, None), attempt)?;
        let now = time_ms()?;
        if locked(state, policy.0[9], now) {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: user is locked, please try again later",
            ));
        }
        let enabled = policy.0[8] != 0 && policy.0[9] != 0;
        let superuser =
            attempt.user.eq_ignore_ascii_case("root") || attempt.user.eq_ignore_ascii_case("dump");
        if !enabled || superuser {
            return Ok(());
        }
        drop(tx);
        let (tx, _permit) = self.write()?;
        let (policy, mut state) = inspect(&View::Write(&tx, attempt.tenant, None), attempt)?;
        let now = time_ms()?;
        if locked(state, policy.0[9], now) {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: user is locked, please try again later",
            ));
        }
        if policy.0[8] == 0 || policy.0[9] == 0 {
            return Ok(());
        }
        // A successful handshake must also obtain the single-writer permit.
        // Otherwise an attacker could hold a write transaction, prevent failed
        // attempts from being recorded, and still test a correct password.
        if attempt.matched && state.locked_at == 0 {
            return Ok(());
        }
        let key = key(attempt.tenant, &attempt.user, attempt.bootstrap);
        let mut table = tx.open_table(ATTEMPTS).map_err(storage)?;
        if attempt.matched {
            table.remove(key.as_str()).map_err(storage)?;
        } else {
            if state.locked_at == 0 {
                state.attempts = state.attempts.saturating_add(1).min(u32::MAX as u64);
                if state.attempts >= policy.0[8] {
                    state.locked_at = now / 1000;
                }
            } else {
                state.locked_at = now / 1000;
            }
            let value = serde_json::to_vec(&state).map_err(storage)?;
            table
                .insert(key.as_str(), value.as_slice())
                .map_err(storage)?;
        }
        drop(table);
        #[cfg(test)]
        roles::lifecycle_checkpoint("login_before_commit")?;
        tx.commit()
            .map_err(|e| storage(format!("login attempt commit outcome unknown: {e}")))?;
        #[cfg(test)]
        roles::lifecycle_checkpoint("login_after_commit")?;
        Ok(())
    }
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

    fn sql(session: &mut Session, statement: &str) {
        session.execute(statement, &[], false).unwrap();
    }

    fn attempt(engine: &Arc<Engine>) -> AuthAttempt {
        let identity = engine
            .internal_account_user("sys", "u", None)
            .unwrap()
            .unwrap();
        AuthAttempt {
            tenant: 0,
            user: identity.session.user,
            user_id: identity.session.user_id,
            bootstrap: false,
            verifier: identity.verifier,
            matched: false,
        }
    }

    #[test]
    fn stale_authentication_cannot_update_recreated_user_or_old_password() {
        let path = std::env::temp_dir().join(format!("mors-retry-stale-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic-old'");
        sql(
            &mut session,
            "SET GLOBAL connection_control_max_connection_delay=300000",
        );
        let old = attempt(&engine);
        sql(&mut session, "ALTER USER u IDENTIFIED BY 'synthetic-new'");
        assert_eq!(engine.record_auth_attempt(&old).unwrap_err().code, 1045);
        let updated = attempt(&engine);
        sql(&mut session, "DROP USER u");
        sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic-new'");
        assert_eq!(engine.record_auth_attempt(&updated).unwrap_err().code, 1045);
        let current = attempt(&engine);
        assert_ne!(current.user_id, updated.user_id);
        engine.record_auth_attempt(&current).unwrap();
        assert_eq!(
            session
                .execute(
                    "SELECT login_attempts FROM mo_catalog.mo_user WHERE user_name='u'",
                    &[],
                    false
                )
                .unwrap()
                .rows,
            vec![vec![Cell::Int(1)]]
        );
        drop((session, engine));
        Engine::open(&path).unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retry_fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_RETRY_PATH") else {
            return;
        };
        let engine = Engine::open(Path::new(&path)).unwrap();
        assert!(engine.record_auth_attempt(&attempt(&engine)).is_err());
    }

    #[test]
    fn attempt_commit_survives_failure_and_crash_atomically() {
        for stage in ["login_before_commit", "login_after_commit"] {
            for crash in [false, true] {
                let path = std::env::temp_dir().join(format!(
                    "mors-retry-fault-{}-{stage}-{crash}",
                    std::process::id()
                ));
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic'");
                sql(
                    &mut session,
                    "SET GLOBAL connection_control_max_connection_delay=300000",
                );
                drop((session, engine));
                let log = path.join("child.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "engine::login_control::tests::retry_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_RETRY_PATH", &path)
                    .env(
                        if crash {
                            "MORS_TEST_ROLE_CRASH"
                        } else {
                            "MORS_TEST_ROLE_FAIL"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(fs::File::create(&log).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                if crash {
                    while !fs::read_to_string(&log)
                        .unwrap()
                        .contains(&format!("role-checkpoint:{stage}"))
                    {
                        assert!(
                            child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                            "checkpoint not reached"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    while child.try_wait().unwrap().is_none() {
                        assert!(Instant::now() < deadline, "fault child timed out");
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let rows = engine
                    .session()
                    .execute(
                        "SELECT login_attempts FROM mo_catalog.mo_user WHERE user_name='u'",
                        &[],
                        false,
                    )
                    .unwrap()
                    .rows;
                assert_eq!(
                    rows,
                    vec![vec![Cell::Int(i64::from(stage == "login_after_commit"))]],
                    "{stage} {crash}"
                );
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    #[test]
    fn corrupt_attempts_fail_closed_on_reopen() {
        for damage in ["record", "orphan", "version", "missing"] {
            let path = std::env::temp_dir().join(format!(
                "mors-retry-corrupt-{}-{damage}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic'");
            sql(
                &mut session,
                "SET GLOBAL connection_control_max_connection_delay=300000",
            );
            drop((session, engine));
            let db = Database::builder()
                .create(path.join(if cfg!(feature = "rocks-sql") {
                    "mors.rocks"
                } else {
                    "mors.redb"
                }))
                .unwrap();
            let tx = db.begin_write().unwrap();
            match damage {
                "record" => {
                    tx.open_table(ATTEMPTS)
                        .unwrap()
                        .insert(key(0, "u", false).as_str(), &b"bad"[..])
                        .unwrap();
                }
                "orphan" => {
                    tx.open_table(ATTEMPTS)
                        .unwrap()
                        .insert(
                            key(0, "missing", false).as_str(),
                            &b"{\"attempts\":1,\"locked_at\":0}"[..],
                        )
                        .unwrap();
                }
                "version" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 36)
                        .unwrap();
                }
                "missing" => {
                    tx.delete_table(ATTEMPTS).unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
            drop(db);
            assert!(Engine::open(&path).is_err(), "{damage}");
            fs::remove_dir_all(path).unwrap();
        }
    }
}
