//! Durable per-tenant database write protection for non-administrator roles.
use super::*;
use crate::kv::TableDefinition;
use sqlparser::{
    ast::{ShowStatementFilter, Statement},
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

const SETTINGS: TableDefinition<u64, &str> = TableDefinition::new("protected_databases_v1");
const VERSION: u64 = 71;
const VARIABLE: &str = "protected_databases";

fn word(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(value))
}

fn read_table(table: &impl ReadableTable<u64, &'static str>, tenant: u64) -> Result<String> {
    Ok(table
        .get(tenant)
        .map_err(storage)?
        .map(|value| value.value().to_owned())
        .unwrap_or_default())
}

pub(super) fn current(view: &View<'_>) -> Result<String> {
    match view {
        View::Read(tx, tenant, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            if version < VERSION {
                return Ok(String::new());
            }
            read_table(&tx.open_table(SETTINGS).map_err(storage)?, *tenant)
        }
        View::Write(tx, tenant, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            if version < VERSION {
                return Ok(String::new());
            }
            read_table(&tx.open_table(SETTINGS).map_err(storage)?, *tenant)
        }
    }
}

fn contains(list: &str, database: &str) -> bool {
    list.split(',')
        .any(|item| crate::schema::name_eq(item.trim(), database))
}

pub(crate) fn check(view: &View<'_>, database: &str) -> Result<()> {
    if contains(&current(view)?, database) {
        return Err(roles::denied());
    }
    Ok(())
}

pub(super) fn authorize(
    view: &View<'_>,
    command: &crate::sql::Command,
    database: &str,
) -> Result<()> {
    use crate::sql::Command;
    use sqlparser::ast::{FromTable, Statement};
    match command {
        Command::DropDatabase(name, _)
        | Command::RestoreDatabase { database: name, .. }
        | Command::RestoreTable { database: name, .. } => {
            return check(view, name);
        }
        _ => {}
    }
    let name = match command {
        Command::Create(create, ..) if !create.temporary => &create.name,
        Command::CreateIndex(name, ..)
        | Command::DropIndex(name, ..)
        | Command::Alter(name, ..)
        | Command::CreateView(name, ..)
        | Command::Drop(name, _)
        | Command::DropView(name, _)
        | Command::Truncate(name) => name,
        Command::Load(load) => &load.table,
        Command::Insert(insert, _) => &insert.table_name,
        Command::Update(statement, ..) => {
            let Statement::Update { table, .. } = statement.as_ref() else {
                unreachable!()
            };
            crate::sql::relation(table)?
        }
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(tables) = &delete.from else {
                return Ok(());
            };
            let Some(table) = tables.first() else {
                return Ok(());
            };
            crate::sql::relation(table)?
        }
        _ => return Ok(()),
    };
    let qualified = crate::schema::table_name(name, database)?;
    let (database, _) = qualified
        .split_once('.')
        .ok_or_else(|| storage("invalid protected database target"))?;
    check(view, database)
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(SETTINGS).map_err(storage)?;
    Ok(())
}

pub(super) fn validate(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == SETTINGS.name());
    if present != (version >= VERSION) {
        return Err(storage("invalid protected database metadata version"));
    }
    if !present {
        return Ok(());
    }
    let settings = tx.open_table(SETTINGS).map_err(storage)?;
    for item in settings.iter().map_err(storage)? {
        let (tenant, value) = item.map_err(storage)?;
        let tenant = tenant.value();
        let value = value.value();
        if value.is_empty()
            || value.len() > MAX_REQUEST
            || (tenant != 0
                && tx
                    .open_table(TENANTS)
                    .map_err(storage)?
                    .get(tenant)
                    .map_err(storage)?
                    .map(|value| value.value())
                    != Some(1))
        {
            return Err(storage("invalid protected database setting"));
        }
    }
    Ok(())
}

pub(super) fn load(tx: &WriteTransaction, version: u64) -> Result<BTreeMap<u64, String>> {
    let mut globals = BTreeMap::new();
    if version < VERSION {
        return Ok(globals);
    }
    for item in tx
        .open_table(SETTINGS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (tenant, value) = item.map_err(storage)?;
        globals.insert(tenant.value(), value.value().to_owned());
    }
    Ok(globals)
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    if version >= VERSION {
        tx.open_table(SETTINGS)
            .map_err(storage)?
            .remove(tenant)
            .map_err(storage)?;
    }
    Ok(())
}

fn validate_setting_change(current: &str, value: &str) -> Result<bool> {
    if !current.is_empty() && value.is_empty() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: protected_databases cannot be cleared directly",
        ));
    }
    Ok(current != value)
}

impl Engine {
    pub(super) fn protected_databases_global(&self, tenant: u64) -> String {
        self.protected_databases_globals
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&tenant)
            .cloned()
            .unwrap_or_default()
    }

    fn set_protected_databases_global(self: &Arc<Self>, tenant: u64, value: &str) -> Result<()> {
        {
            let globals = self
                .protected_databases_globals
                .read()
                .unwrap_or_else(|error| error.into_inner());
            let current = globals.get(&tenant).map_or("", String::as_str);
            if !validate_setting_change(current, value)? {
                return Ok(());
            }
        }
        // Cache locks must not be held while waiting for the database writer.
        let (tx, _permit) = self.write()?;
        {
            let globals = self
                .protected_databases_globals
                .read()
                .unwrap_or_else(|error| error.into_inner());
            let current = globals.get(&tenant).map_or("", String::as_str);
            if !validate_setting_change(current, value)? {
                return Ok(());
            }
        }
        View::Write(&tx, tenant, None).check_tenant()?;
        initialize_format(&tx, crate::storage::FormatFeature::PersistedType)?;
        crate::indexes::initialize(&tx)?;
        crate::ivfflat::initialize(&tx)?;
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            tx.open_table(SETTINGS)
                .map_err(storage)?
                .insert(tenant, value)
                .map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            format
                .insert("version", version.max(VERSION))
                .map_err(storage)?;
        }
        #[cfg(test)]
        checkpoint("before_commit")?;
        tx.commit().map_err(|error| {
            storage(format!(
                "protected database setting commit outcome unknown: {error}"
            ))
        })?;
        #[cfg(test)]
        checkpoint("after_commit")?;
        // Publish before releasing the writer permit to preserve commit order.
        self.protected_databases_globals
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(tenant, value.to_owned());
        Ok(())
    }

    pub(super) fn forget_protected_databases_global(&self, tenant: u64) {
        self.protected_databases_globals
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&tenant);
    }
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let prefix = sql.trim_start();
    if !prefix
        .get(..4)
        .is_some_and(|value| value.eq_ignore_ascii_case("show"))
        && !prefix
            .get(..3)
            .is_some_and(|value| value.eq_ignore_ascii_case("set"))
        && !prefix.starts_with("/*")
        && !prefix.starts_with("--")
        && !prefix.starts_with('#')
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    if word(
        raw.iter()
            .find(|token| !matches!(token, Token::Whitespace(_))),
        "show",
    ) {
        let Statement::ShowVariables {
            filter: Some(ShowStatementFilter::Like(pattern)),
            global,
            session: session_scope,
        } = crate::sql::parse(sql)?
        else {
            return Ok(None);
        };
        if !pattern.eq_ignore_ascii_case(VARIABLE) {
            return Ok(None);
        }
        if !params.is_empty() || global && session_scope {
            return Err(Error::unsupported(
                "SHOW VARIABLES options are not implemented",
            ));
        }
        let value = if global {
            session.engine.protected_databases_global(session.tenant)
        } else {
            session.protected_databases.clone()
        };
        return Ok(Some(Reply {
            columns: vec![
                Column::new("Variable_name".into(), &Kind::Text),
                Column::new("Value".into(), &Kind::Text),
            ],
            rows: if prepare {
                Vec::new()
            } else {
                vec![vec![Cell::Text(VARIABLE.into()), Cell::Text(value)]]
            },
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }));
    }
    let mut statement_started = false;
    let comments = raw.iter().any(|token| match token {
        Token::Whitespace(
            Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
        ) => statement_started,
        Token::Whitespace(_) => false,
        _ => {
            statement_started = true;
            false
        }
    });
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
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
    if !word(tokens.get(index), VARIABLE) && !word(tokens.get(index), "@@protected_databases") {
        return Ok(None);
    }
    if !global {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: the system variable is global",
        ));
    }
    if session.principal.is_some() {
        return Err(roles::denied());
    }
    if prepare
        || !params.is_empty()
        || comments
        || session.transaction.is_some()
        || tokens.get(index + 1) != Some(&Token::Eq)
        || tokens.len() != index + 3
    {
        return Err(Error::unsupported(
            "protected_databases assignment options are not implemented",
        ));
    }
    let value = match &tokens[index + 2] {
        Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("default") =>
        {
            ""
        }
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
        _ => {
            return Err(Error::new(
                20101,
                "HY000",
                "invalid protected_databases value",
            ));
        }
    };
    session
        .engine
        .set_protected_databases_global(session.tenant, value)?;
    Ok(Some(Reply {
        in_transaction: session.transaction.is_some(),
        ..Reply::default()
    }))
}

#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_PROTECTED_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected protected database setting failure"));
    }
    if std::env::var("MORS_TEST_PROTECTED_CRASH").as_deref() == Ok(stage) {
        println!("protected-checkpoint:{stage}");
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
        std::env::temp_dir().join(format!("mors-protected-{}-{name}", std::process::id()))
    }

    fn sql(session: &mut Session, text: &str) -> Reply {
        session
            .execute(text, &[], false)
            .unwrap_or_else(|error| panic!("{text}: {error:?}"))
    }

    #[test]
    fn global_setting_releases_cache_lock_while_waiting_for_writer() {
        let path = path("writer-wait-lock-order");
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut writer = engine.session();
        sql(&mut writer, "CREATE TABLE t (id INT PRIMARY KEY)");
        sql(&mut writer, "BEGIN");
        sql(&mut writer, "INSERT INTO t VALUES (1)");

        let setter_engine = engine.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let setter = std::thread::spawn(move || {
            let mut session = setter_engine.session();
            ready_tx.send(()).unwrap();
            session.execute("SET GLOBAL protected_databases = 'ordinary'", &[], false)
        });
        ready_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let cache_lock_available = engine.protected_databases_globals.try_read().is_ok();

        drop(writer);
        assert!(setter.join().unwrap().is_ok());
        assert_eq!(engine.protected_databases_global(0), "ordinary");
        drop(engine);
        fs::remove_dir_all(path).unwrap();
        assert!(
            cache_lock_available,
            "SET GLOBAL held the cache write lock while waiting for the database writer"
        );
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn setting_fault_child() {
        let path = std::env::var("MORS_TEST_PROTECTED_PATH").expect("missing parent test fixture");
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let mut session = engine.session();
        let _ = session.execute("SET GLOBAL protected_databases = 'new'", &[], false);
    }

    #[test]
    fn global_setting_survives_failure_and_process_crash_atomically() {
        for stage in ["before_commit", "after_commit"] {
            for crash in [false, true] {
                let path = path(&format!("{stage}-{crash}"));
                let engine = Engine::open(&path).unwrap();
                let mut session = engine.session();
                sql(&mut session, "SET GLOBAL protected_databases = 'old'");
                drop((session, engine));
                let log = path.join("child.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::protected_databases::tests::setting_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_PROTECTED_PATH", &path)
                    .env(
                        if crash {
                            "MORS_TEST_PROTECTED_CRASH"
                        } else {
                            "MORS_TEST_PROTECTED_FAIL"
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
                            .contains(&format!("protected-checkpoint:{stage}"))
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
                let expected = if stage == "after_commit" {
                    "new"
                } else {
                    "old"
                };
                assert_eq!(engine.protected_databases_global(0), expected);
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
