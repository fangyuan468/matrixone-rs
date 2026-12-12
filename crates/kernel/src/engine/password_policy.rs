//! Durable per-tenant password validation settings.
use super::*;
use crate::password_policy::{Policy, SPECS};
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

const PREFIX: &str = "password_policy/";
const END: &str = "password_policy0";

fn key(tenant: u64, index: usize) -> String {
    format!("{PREFIX}{tenant:016x}/{index}")
}

fn read_table(table: &impl ReadableTable<&'static str, u64>, tenant: u64) -> Result<Policy> {
    let mut policy = Policy::default();
    for (index, value) in policy.0.iter_mut().enumerate() {
        if let Some(stored) = table.get(key(tenant, index).as_str()).map_err(storage)? {
            *value = stored.value();
        }
    }
    Ok(policy)
}

pub(super) fn validate(policy: Policy, password: &str, target: &str, actor: &str) -> Result<()> {
    policy
        .validate(password, target, actor)
        .map_err(|reason| Error::new(20301, "HY000", reason))
}

pub(super) fn read(view: &View<'_>) -> Result<Policy> {
    match view {
        View::Read(tx, tenant, _) => read_table(&tx.open_table(FORMAT).map_err(storage)?, *tenant),
        View::Write(tx, tenant, _) => read_table(&tx.open_table(FORMAT).map_err(storage)?, *tenant),
    }
}

pub(super) fn current(engine: &Engine, tenant: u64) -> Result<Policy> {
    let tx = engine.db.begin_read().map_err(storage)?;
    let view = View::Read(&tx, tenant, None);
    view.check_tenant()?;
    read(&view)
}

pub(super) fn actor_name(
    tx: &WriteTransaction,
    tenant: u64,
    actor: roles::Actor<'_>,
) -> Result<String> {
    if let Some((identity, _, _)) = actor {
        return Ok(identity.user.clone());
    }
    if tenant == 0 {
        if !super::bootstrap::initialized(tx)? {
            return Ok(String::new());
        }
        let table = tx
            .open_table(super::bootstrap::BOOTSTRAP)
            .map_err(storage)?;
        let name = table
            .get("name")
            .map_err(storage)?
            .ok_or_else(|| storage("missing bootstrap name"))?;
        return Ok(std::str::from_utf8(name.value())
            .map_err(storage)?
            .to_owned());
    }
    let prefix = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    let admins = tx.open_table(super::accounts::ADMINS).map_err(storage)?;
    let mut entries = admins
        .range(prefix.as_str()..end.as_str())
        .map_err(storage)?;
    match entries.next() {
        Some(item) => {
            let (name, _) = item.map_err(storage)?;
            Ok(name
                .value()
                .strip_prefix(&prefix)
                .ok_or_else(|| storage("invalid account administrator"))?
                .to_owned())
        }
        None => Ok(String::new()),
    }
}

pub(super) fn validate_catalog(tx: &WriteTransaction, version: u64) -> Result<()> {
    let format = tx.open_table(FORMAT).map_err(storage)?;
    for item in format.range(PREFIX..END).map_err(storage)? {
        let (stored_key, value) = item.map_err(storage)?;
        let suffix = stored_key.value().strip_prefix(PREFIX).unwrap();
        let (tenant, index) = suffix
            .split_once('/')
            .ok_or_else(|| storage("invalid password policy key"))?;
        let tenant = u64::from_str_radix(tenant, 16)
            .map_err(|_| storage("invalid password policy tenant"))?;
        let index: usize = index
            .parse()
            .map_err(|_| storage("invalid password policy index"))?;
        let valid = SPECS
            .get(index)
            .is_some_and(|spec| value.value() <= spec.max);
        if version
            < if index < 8 {
                36
            } else if index < 10 {
                37
            } else {
                39
            }
            || key(tenant, index) != stored_key.value()
            || !valid
            || (tenant != 0
                && tx
                    .open_table(TENANTS)
                    .map_err(storage)?
                    .get(tenant)
                    .map_err(storage)?
                    .map(|v| v.value())
                    != Some(1))
        {
            return Err(storage("invalid password policy metadata"));
        }
    }
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    for index in 0..SPECS.len() {
        format
            .remove(key(tenant, index).as_str())
            .map_err(storage)?;
    }
    Ok(())
}

fn word(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(value))
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if !sql
        .trim_start()
        .get(..3)
        .is_some_and(|s| s.eq_ignore_ascii_case("set"))
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let comments = raw.iter().any(|t| {
        matches!(
            t,
            Token::Whitespace(
                Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)
            )
        )
    });
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    if !word(tokens.first(), "set") {
        return Ok(None);
    }
    let mut index = 1;
    let mut global = false;
    if word(tokens.get(index), "global")
        || word(tokens.get(index), "session")
        || word(tokens.get(index), "local")
    {
        global = word(tokens.get(index), "global");
        index += 1;
    } else if word(tokens.get(index), "@@global") || word(tokens.get(index), "@@session") {
        global = word(tokens.get(index), "@@global");
        index += 1;
        if tokens.get(index) != Some(&Token::Period) {
            return Ok(None);
        }
        index += 1;
    }
    let Some(Token::Word(first)) = tokens.get(index) else {
        return Ok(None);
    };
    if first.quote_style.is_some() {
        return Ok(None);
    }
    let first = first.value.strip_prefix("@@").unwrap_or(&first.value);
    if !first.eq_ignore_ascii_case("validate_password")
        && !first.eq_ignore_ascii_case("connection_control_failed_connections_threshold")
        && !first.eq_ignore_ascii_case("connection_control_max_connection_delay")
        && !first.eq_ignore_ascii_case("password_history")
        && !first.eq_ignore_ascii_case("password_reuse_interval")
    {
        return Ok(None);
    }
    index += 1;
    let mut name = first.to_owned();
    if tokens.get(index) == Some(&Token::Period) {
        let Some(Token::Word(part)) = tokens.get(index + 1) else {
            return Ok(None);
        };
        if part.quote_style.is_some() {
            return Ok(None);
        }
        name.push('.');
        name.push_str(&part.value);
        index += 2;
    }
    let Some(setting) = crate::password_policy::index(&name) else {
        return Ok(None);
    };
    if !global {
        return Err(Error::new(
            20101,
            "HY000",
            "password policy variable is global",
        ));
    }
    if session.principal.is_some() {
        return Err(roles::denied());
    }
    if prepare
        || !params.is_empty()
        || comments
        || session.transaction.is_some()
        || tokens.get(index) != Some(&Token::Eq)
        || tokens.len() != index + 2
    {
        return Err(Error::unsupported(
            "password policy assignment options are not implemented",
        ));
    }
    let spec = &SPECS[setting];
    let text = match &tokens[index + 1] {
        Token::Word(w) if w.quote_style.is_none() => w.value.as_str(),
        Token::Number(v, _) | Token::SingleQuotedString(v) | Token::DoubleQuotedString(v) => {
            v.as_str()
        }
        _ => return Err(Error::new(20101, "HY000", "invalid password policy value")),
    };
    let value = if text.eq_ignore_ascii_case("default") {
        Some(spec.default)
    } else if (spec.name == "validate_password.policy" && text.eq_ignore_ascii_case("medium"))
        || (spec.boolean && (text.eq_ignore_ascii_case("on") || text.eq_ignore_ascii_case("true")))
    {
        Some(1)
    } else if (spec.name == "validate_password.policy" && text.eq_ignore_ascii_case("low"))
        || (spec.boolean
            && (text.eq_ignore_ascii_case("off") || text.eq_ignore_ascii_case("false")))
    {
        Some(0)
    } else {
        text.parse::<u64>().ok()
    };
    let value = value
        .filter(|v| *v <= spec.max)
        .ok_or_else(|| Error::new(20101, "HY000", "invalid password policy value"))?;
    let (tx, _permit) = session.engine.write()?;
    View::Write(&tx, session.tenant, None).check_tenant()?;
    roles::prepare_view_objects_format(&tx)?;
    if setting >= 8 {
        super::login_control::initialize(&tx)?;
    }
    if setting >= 10 {
        super::password_history::initialize(&tx)?;
    }
    {
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        format
            .insert(key(session.tenant, setting).as_str(), value)
            .map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        format
            .insert(
                "version",
                version.max(if setting < 8 {
                    36
                } else if setting < 10 {
                    37
                } else {
                    39
                }),
            )
            .map_err(storage)?;
    }
    #[cfg(test)]
    checkpoint("before_commit")?;
    tx.commit()
        .map_err(|e| storage(format!("password policy commit outcome unknown: {e}")))?;
    #[cfg(test)]
    checkpoint("after_commit")?;
    Ok(Some(Reply {
        in_transaction: false,
        ..Reply::default()
    }))
}

#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_POLICY_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected password policy failure"));
    }
    if std::env::var("MORS_TEST_POLICY_CRASH").as_deref() == Ok(stage) {
        println!("policy-checkpoint:{stage}");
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

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
    }

    #[test]
    fn show_password_policy_distinguishes_connection_and_committed_global_values() {
        let path = std::env::temp_dir().join(format!("mors-password-show-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut setter = engine.session();
        let mut existing = engine.session();
        sql(&mut setter, "SET GLOBAL validate_password = on");
        sql(&mut setter, "SET GLOBAL validate_password.length = 12");
        let mut later = engine.session();
        let show = sql(&mut later, "SHOW VARIABLES LIKE '%VALIDATE_PASSWORD%'");
        assert_eq!(
            show.columns
                .iter()
                .map(|c| (&*c.name, &*c.kind))
                .collect::<Vec<_>>(),
            vec![
                ("Variable_name", "show_variable"),
                ("Value", "show_variable")
            ],
        );
        assert_eq!(
            show.rows,
            [
                ("validate_password", "on"),
                ("validate_password.changed_characters_percentage", "0"),
                ("validate_password.check_user_name", "on"),
                ("validate_password.length", "12"),
                ("validate_password.mixed_case_count", "1"),
                ("validate_password.number_count", "1"),
                ("validate_password.policy", "0"),
                ("validate_password.special_char_count", "1"),
            ]
            .map(|(name, value)| vec![Cell::Text(name.into()), Cell::Text(value.into())])
        );
        sql(&mut existing, "START TRANSACTION READ ONLY");
        sql(&mut setter, "SET GLOBAL validate_password.length = 14");
        for (scope, value) in [("SESSION", "8"), ("GLOBAL", "14")] {
            let reply = sql(
                &mut existing,
                &format!("SHOW {scope} VARIABLES LIKE 'validate_password.lengt_'"),
            );
            assert!(reply.in_transaction);
            assert_eq!(
                reply.rows,
                vec![vec![
                    Cell::Text("validate_password.length".into()),
                    Cell::Text(value.into())
                ]]
            );
        }
        sql(&mut existing, "COMMIT");
        for pattern in ["validate_password.missing", r"validate\_password.length"] {
            let reply = sql(&mut later, &format!("SHOW VARIABLES LIKE '{pattern}'"));
            assert!(reply.rows.is_empty());
            assert_eq!(reply.columns.len(), 2);
        }
        let lifecycle = sql(&mut later, "SHOW VARIABLES LIKE '%connection_control_%'");
        assert_eq!(
            lifecycle.rows,
            [
                ("connection_control_failed_connections_threshold", "3"),
                ("connection_control_max_connection_delay", "0"),
            ]
            .map(|(name, value)| vec![Cell::Text(name.into()), Cell::Text(value.into())])
        );
        assert_eq!(
            later
                .execute("SHOW VARIABLES LIKE '%'", &[], false)
                .unwrap_err()
                .code,
            1235
        );
        drop((existing, later, setter, engine));
        let engine = Engine::open(&path).unwrap();
        let reply = sql(
            &mut engine.session(),
            "SHOW VARIABLES LIKE 'validate_password.length'",
        );
        assert_eq!(
            reply.rows,
            vec![vec![
                Cell::Text("validate_password.length".into()),
                Cell::Text("14".into())
            ]]
        );
        drop(engine);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn tenant_policy_checks_create_and_alter_and_survives_restart() {
        let path =
            std::env::temp_dir().join(format!("mors-password-policy-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut sys = engine.session();
        sql(
            &mut sys,
            "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'fixture-admin'",
        );
        sql(
            &mut sys,
            "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'fixture-admin'",
        );
        let a = engine
            .internal_account_admin("a", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let b = engine
            .internal_account_admin("b", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut one = engine.session_for_tenant(a).unwrap();
        let mut two = engine.session_for_tenant(b).unwrap();
        sql(&mut one, "CREATE USER existing IDENTIFIED BY 'weak'");
        sql(&mut one, "SET GLOBAL validate_password = on");
        sql(&mut one, "SET GLOBAL validate_password.length = 12");
        assert_eq!(
            sql(&mut one, "SELECT @@global.validate_password.length").rows,
            vec![vec![Cell::Int(12)]]
        );
        assert_eq!(
            sql(&mut two, "SELECT @@global.validate_password.length").rows,
            vec![vec![Cell::Int(8)]]
        );
        for statement in [
            "CREATE USER one IDENTIFIED BY 'weak'",
            "ALTER USER existing IDENTIFIED BY 'weak'",
        ] {
            let error = one.execute(statement, &[], false).unwrap_err();
            assert_eq!(error.code, 20301);
            assert!(!error.message.contains("weak"));
        }
        sql(&mut two, "CREATE USER one IDENTIFIED BY 'weak'");
        sql(&mut one, "CREATE USER one IDENTIFIED BY 'synthetic-pw'");
        sql(&mut one, "ALTER USER existing IDENTIFIED BY 'synthetic-pw'");
        assert_eq!(
            one.execute("SET GLOBAL validate_password.length = 1025", &[], false)
                .unwrap_err()
                .code,
            20101
        );
        assert_eq!(
            sql(&mut one, "SELECT @@global.validate_password.length").rows,
            vec![vec![Cell::Int(12)]]
        );
        sql(&mut one, "SET GLOBAL validate_password.policy = 'MeDiUm'");
        assert_eq!(
            sql(&mut one, "SELECT @@global.validate_password.policy").rows,
            vec![vec![Cell::Int(1)]]
        );
        assert_eq!(
            one.execute("SET GLOBAL validate_password.policy = 'HIGH'", &[], false)
                .unwrap_err()
                .code,
            20101
        );
        assert_eq!(
            one.execute("CREATE USER med IDENTIFIED BY 'synthetic-pw'", &[], false)
                .unwrap_err()
                .code,
            20301
        );
        sql(&mut one, "CREATE USER med IDENTIFIED BY 'Synthetic12!'");
        sql(&mut one, "SET GLOBAL validate_password.policy = 'LOW'");
        assert_eq!(
            sql(&mut one, "SELECT @@global.validate_password.policy").rows,
            vec![vec![Cell::Int(0)]]
        );
        drop((one, two, sys, engine));
        let engine = Engine::open(&path).unwrap();
        let mut one = engine.session_for_tenant(a).unwrap();
        assert_eq!(
            sql(&mut one, "SELECT @@global.validate_password.length").rows,
            vec![vec![Cell::Int(12)]]
        );
        assert_eq!(
            one.execute("CREATE USER after_restart IDENTIFIED BY 'weak'", &[], false)
                .unwrap_err()
                .code,
            20301
        );
        let mut sys = engine.session();
        sql(&mut sys, "DROP ACCOUNT a");
        drop((one, sys, engine));
        Engine::open(&path).unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn policy_fault_child() {
        let Ok(path) = std::env::var("MORS_TEST_POLICY_PATH") else {
            return;
        };
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let statement = if std::env::var("MORS_TEST_HISTORY_POLICY").is_ok() {
            "SET GLOBAL password_history = 3"
        } else if std::env::var("MORS_TEST_RETRY_POLICY").is_ok() {
            "SET GLOBAL connection_control_max_connection_delay = 3000"
        } else {
            "SET GLOBAL validate_password = on"
        };
        assert!(engine.session().execute(statement, &[], false).is_err());
    }

    #[test]
    fn policy_commit_and_format_upgrade_survive_faults_and_crashes_atomically() {
        for policy in ["validation", "retry", "history"] {
            for stage in ["before_commit", "after_commit"] {
                for crash in [false, true] {
                    let path = std::env::temp_dir().join(format!(
                        "mors-policy-fault-{}-{policy}-{stage}-{crash}",
                        std::process::id()
                    ));
                    drop(Engine::open(&path).unwrap());
                    let log = path.join("child.log");
                    let mut command = Command::new(std::env::current_exe().unwrap());
                    command
                        .args([
                            "--exact",
                            "engine::password_policy::tests::policy_fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_POLICY_PATH", &path)
                        .env(
                            if crash {
                                "MORS_TEST_POLICY_CRASH"
                            } else {
                                "MORS_TEST_POLICY_FAIL"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(fs::File::create(&log).unwrap()));
                    if policy == "retry" {
                        command.env("MORS_TEST_RETRY_POLICY", "1");
                    } else if policy == "history" {
                        command.env("MORS_TEST_HISTORY_POLICY", "1");
                    }
                    let mut child = command.spawn().unwrap();
                    if crash {
                        let deadline = Instant::now() + Duration::from_secs(15);
                        loop {
                            if fs::read_to_string(&log)
                                .unwrap()
                                .contains(&format!("policy-checkpoint:{stage}"))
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
                    let query = if policy == "retry" {
                        "SELECT @@global.connection_control_max_connection_delay"
                    } else if policy == "history" {
                        "SELECT @@global.password_history"
                    } else {
                        "SELECT @@global.validate_password"
                    };
                    let value = if policy == "retry" {
                        3000
                    } else if policy == "history" {
                        3
                    } else {
                        1
                    };
                    assert_eq!(
                        sql(&mut session, query).rows,
                        vec![vec![Cell::Int(value * i64::from(stage == "after_commit"))]]
                    );
                    drop((session, engine));
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }

    #[test]
    fn corrupt_password_policy_fails_closed_on_reopen() {
        for damage in ["value", "unknown", "tenant", "version"] {
            let path = std::env::temp_dir().join(format!(
                "mors-policy-corrupt-{}-{damage}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            sql(&mut engine.session(), "SET GLOBAL validate_password = on");
            drop(engine);
            let db = Database::builder().create(path.join("mors.rocks")).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut table = tx.open_table(FORMAT).unwrap();
                match damage {
                    "value" => {
                        table.insert(key(0, 0).as_str(), 2).unwrap();
                    }
                    "unknown" => {
                        table.insert(key(0, 99).as_str(), 1).unwrap();
                    }
                    "tenant" => {
                        table.insert(key(9999, 0).as_str(), 1).unwrap();
                    }
                    "version" => {
                        table.insert("version", 35).unwrap();
                    }
                    _ => unreachable!(),
                }
            }
            tx.commit().unwrap();
            drop(db);
            assert!(Engine::open(&path).is_err(), "{damage}");
            fs::remove_dir_all(path).unwrap();
        }
    }
}
