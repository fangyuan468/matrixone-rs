//! Narrow table PITR SQL entry. All durable state belongs to the Rocks history owner.
use super::*;
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer},
};

fn word(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected))
}
fn expect(tokens: &[Token], i: &mut usize, expected: &str) -> Result<()> {
    if !word(tokens.get(*i), expected) {
        return Err(crate::types::bad(format!(
            "expected {expected} in PITR statement"
        )));
    }
    *i += 1;
    Ok(())
}
fn identifier(tokens: &[Token], i: &mut usize) -> Result<String> {
    let Some(Token::Word(w)) = tokens.get(*i) else {
        return Err(crate::types::bad("expected PITR identifier"));
    };
    *i += 1;
    crate::schema::ident(&w.value)
}
fn text(tokens: &[Token], i: &mut usize) -> Result<String> {
    let Some(Token::SingleQuotedString(value)) = tokens.get(*i) else {
        return Err(crate::types::bad("expected PITR string"));
    };
    *i += 1;
    Ok(value.clone())
}
enum Statement {
    Create {
        name: String,
        database: String,
        table: String,
        hours: u32,
        if_not_exists: bool,
    },
    Restore {
        name: String,
        account: String,
        database: String,
        table: String,
        at: String,
    },
}
fn parse(sql: &str) -> Result<Option<Statement>> {
    let trimmed = sql.trim_start();
    if !["create", "restore"].iter().any(|prefix| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|word| word.eq_ignore_ascii_case(prefix))
    }) && !trimmed.starts_with("/*")
        && !trimmed.starts_with("--")
        && !trimmed.starts_with('#')
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let create = word(tokens.first(), "create") && word(tokens.get(1), "pitr");
    let restore = word(tokens.first(), "restore")
        && tokens
            .windows(2)
            .any(|p| word(p.first(), "from") && word(p.get(1), "pitr"));
    if !create && !restore {
        return Ok(None);
    }
    let mut i = 2;
    let statement = if create {
        let if_not_exists = if word(tokens.get(i), "if") {
            i += 1;
            expect(&tokens, &mut i, "not")?;
            expect(&tokens, &mut i, "exists")?;
            true
        } else {
            false
        };
        let name = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "for")?;
        expect(&tokens, &mut i, "table")?;
        let database = identifier(&tokens, &mut i)?;
        let table = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "range")?;
        let Some(Token::Number(value, _)) = tokens.get(i) else {
            return Err(crate::types::bad("invalid PITR range"));
        };
        let hours: u32 = value
            .parse()
            .map_err(|_| crate::types::bad("invalid PITR range"))?;
        i += 1;
        let unit = text(&tokens, &mut i)?;
        if !unit.eq_ignore_ascii_case("h") {
            return Err(Error::unsupported(
                "only hourly PITR ranges are implemented",
            ));
        }
        if !(1..=100).contains(&hours) {
            return Err(crate::types::bad("PITR range must be 1..100"));
        }
        Statement::Create {
            name,
            database,
            table,
            hours,
            if_not_exists,
        }
    } else {
        if !word(tokens.get(1), "account") {
            return Err(Error::unsupported(
                "only account DATABASE TABLE PITR restore is implemented",
            ));
        }
        let account = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "database")?;
        let database = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "table")?;
        let table = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "from")?;
        expect(&tokens, &mut i, "pitr")?;
        let name = identifier(&tokens, &mut i)?;
        let at = text(&tokens, &mut i)?;
        Statement::Restore {
            name,
            account,
            database,
            table,
            at,
        }
    };
    if i != tokens.len() {
        return Err(Error::unsupported(
            "PITR statement contains unsupported clauses",
        ));
    }
    Ok(Some(statement))
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let Some(statement) = parse(sql)? else {
        return Ok(None);
    };
    if prepare || !params.is_empty() {
        return Err(Error::unsupported("prepared PITR is not implemented"));
    }
    if !session.autocommit || session.transaction.is_some() {
        return Err(Error::unsupported(
            "PITR requires autocommit and no active transaction",
        ));
    }
    let expected = if session.tenant == 0 {
        "moadmin"
    } else {
        "accountadmin"
    };
    if session
        .principal
        .as_ref()
        .is_some_and(|p| p.role != expected)
    {
        return Err(roles::denied());
    }
    let (tx, _permit) = session.engine.write_with_policy(
        session.isolation,
        &session.cancel,
        session.lock_wait_timeout,
    )?;
    let temporary = session
        .temporary
        .as_ref()
        .map(temporary::Temporary::read)
        .transpose()?;
    let view = View::Write(&tx, session.tenant, temporary.as_ref());
    view.check_tenant()?;
    if let Some(principal) = &session.principal {
        roles::check(
            &view,
            principal,
            false,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    let (policy, database, table) = match &statement {
        Statement::Create {
            name,
            database,
            table,
            ..
        }
        | Statement::Restore {
            name,
            database,
            table,
            ..
        } => (name, database, table),
    };
    if view.virtual_system_database(database)?
        || view.subscription(session.tenant, database)?.is_some()
    {
        return Err(Error::unsupported(
            "PITR requires a local ordinary database",
        ));
    }
    let logical = format!("{database}.{table}");
    if view.temporary(&logical)?.is_some() {
        return Err(Error::unsupported(
            "PITR on temporary tables is not implemented",
        ));
    }
    let schema = view.schema(&logical)?;
    let id = schema
        .id
        .ok_or_else(|| Error::unsupported("PITR requires a persistent table ID"))?;
    let physical = crate::storage::tenant_key(session.tenant, &logical);
    let policy_key = crate::storage::tenant_key(session.tenant, policy);
    let invalid = |e: std::io::Error| Error::new(1105, "HY000", format!("PITR: {e}"));
    match statement {
        Statement::Create {
            hours,
            if_not_exists,
            ..
        } => tx
            .create_history_policy(&policy_key, &physical, id, hours, if_not_exists)
            .map_err(invalid)?,
        Statement::Restore { account, at, .. } => {
            if account != publication::account_name(&view, session.tenant)? {
                return Err(roles::denied());
            }
            // The current subset accepts canonical UTC timestamps. MO uses its server local zone.
            let value = chrono::NaiveDateTime::parse_from_str(&at, "%Y-%m-%d %H:%M:%S%.f")
                .map_err(|_| crate::types::bad("invalid PITR timestamp"))?;
            let nanos = value
                .and_utc()
                .timestamp_nanos_opt()
                .and_then(|v| u64::try_from(v).ok())
                .ok_or_else(|| crate::types::bad("PITR timestamp outside supported range"))?;
            tx.restore_history_policy(&policy_key, &physical, nanos)
                .map_err(invalid)?;
        }
    }
    check_cancel(&session.cancel)?;
    tx.commit()
        .map_err(|e| storage(format!("PITR commit outcome unknown: {e}")))?;
    Ok(Some(Reply::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
    }
    fn stamp() -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        chrono::DateTime::from_timestamp(now.as_secs() as i64, now.subsec_nanos())
            .unwrap()
            .format("%Y-%m-%d %H:%M:%S%.9f")
            .to_string()
    }
    #[test]
    fn sql_restore_reconstructs_deleted_inserted_and_updated_rows_after_reopen() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-sql-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut1;
        let cut2;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
            sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
            cut1 = stamp();
            sql(&mut s, "DELETE FROM t WHERE id=1");
            sql(&mut s, "UPDATE t SET v=30 WHERE id=2");
            sql(&mut s, "INSERT INTO t VALUES(3,40)");
            cut2 = stamp();
            sql(&mut s, "DELETE FROM t WHERE id=2");
            sql(&mut s, "INSERT INTO t VALUES(4,50)");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut1}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ]
            );
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut2}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(2), Cell::Int(30)],
                    vec![Cell::Int(3), Cell::Int(40)]
                ]
            );
            assert!(s.execute("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '2100-01-01 00:00:00'", &[], false).is_err());
            assert_eq!(sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows.len(), 2);
            let rejected = s.execute("DROP TABLE t", &[], false).unwrap_err();
            assert_eq!(rejected.code, 1235);
            sql(&mut s, "UPDATE t SET v=31 WHERE id=2");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            assert_eq!(sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows.len(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn table_history_and_segmented_load_coexist_in_both_upgrade_orders() {
        for history_first in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "mors-pitr-load-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let root = dir.join("db");
            let input = dir.join("rows.tsv");
            std::fs::write(&input, "1\t10\n2\t20\n").unwrap();
            let cut;
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(&mut s, "CREATE TABLE imported(id INT PRIMARY KEY, v INT)");
                sql(&mut s, "CREATE TABLE protected(id INT PRIMARY KEY, v INT)");
                let add_policy = "CREATE PITR p FOR TABLE default protected RANGE 1 'h'";
                if history_first {
                    sql(&mut s, add_policy);
                }
                sql(
                    &mut s,
                    &format!("LOAD DATA INFILE '{}' INTO TABLE imported", input.display()),
                );
                if !history_first {
                    sql(&mut s, add_policy);
                }
                let rejected = s
                    .execute(
                        "CREATE PITR invalid FOR TABLE default imported RANGE 1 'h'",
                        &[],
                        false,
                    )
                    .unwrap_err();
                assert!(rejected.message.contains("published generation"));
                cut = stamp();
                sql(
                    &mut s,
                    &format!(
                        "LOAD DATA INFILE '{}' INTO TABLE protected",
                        input.display()
                    ),
                );
                sql(&mut s, "UPDATE imported SET v=11 WHERE id=1");
            }
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(
                    &mut s,
                    &format!(
                        "RESTORE ACCOUNT sys DATABASE default TABLE protected FROM PITR p '{cut}'"
                    ),
                );
                assert!(sql(&mut s, "SELECT id FROM protected").rows.is_empty());
                assert_eq!(
                    sql(&mut s, "SELECT v FROM imported ORDER BY id").rows,
                    vec![vec![Cell::Int(11)], vec![Cell::Int(20)]]
                );
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn rejects_unsupported_shapes_ranges_and_transactions() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-invalid-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                "CREATE TABLE t(id INT PRIMARY KEY, v INT, KEY ix(v))",
            );
            assert!(
                s.execute("CREATE PITR p FOR TABLE default t RANGE 1 'h'", &[], false)
                    .is_err()
            );
            sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY)");
            sql(
                &mut s,
                "CREATE TABLE child(id INT PRIMARY KEY, parent_id INT, FOREIGN KEY (parent_id) REFERENCES parent(id))",
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 1 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 0 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 101 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut s, "BEGIN");
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 1 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut s, "ROLLBACK");
            sql(&mut s, "CREATE TABLE target(id INT PRIMARY KEY)");
            sql(&mut s, "INSERT INTO target VALUES(1)");
            sql(
                &mut s,
                "CREATE PITR target_p FOR TABLE default target RANGE 1 'h'",
            );
            let cut = stamp();
            sql(
                &mut s,
                "CREATE TABLE dependent(id INT PRIMARY KEY, target_id INT, FOREIGN KEY (target_id) REFERENCES target(id))",
            );
            sql(&mut s, "INSERT INTO dependent VALUES(1,1)");
            assert!(s.execute(&format!("RESTORE ACCOUNT sys DATABASE default TABLE target FROM PITR target_p '{cut}'"), &[], false).unwrap_err().message.contains("inbound foreign key"));
            assert_eq!(
                sql(&mut s, "SELECT id FROM target").rows,
                vec![vec![Cell::Int(1)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn restore_fault_child() {
        let Ok(root) = std::env::var("MORS_TEST_RESTORE_ROOT") else {
            return;
        };
        let cut = std::env::var("MORS_TEST_RESTORE_CUT").unwrap();
        let engine = Engine::open(std::path::Path::new(&root)).unwrap();
        let mut s = engine.session();
        let result = s.execute(
            &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
            &[],
            false,
        );
        let error = result.unwrap_err();
        assert!(error.message.contains("injected ownership failure"));
        println!("restore injected failure: {}", error.message);
    }
    #[test]
    fn restore_failure_and_kill_leave_old_rows_intact() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for mode in ["fail", "crash"] {
            let root = std::env::temp_dir().join(format!(
                "mors-pitr-restore-{mode}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let cut;
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
                sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
                sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
                cut = stamp();
                sql(&mut s, "DELETE FROM t");
                sql(&mut s, "INSERT INTO t VALUES(3,30),(4,40)");
            }
            let log = root.join("restore-child.log");
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "engine::pitr_sql::tests::restore_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_RESTORE_ROOT", &root)
                .env("MORS_TEST_RESTORE_CUT", &cut)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    "pitr_restore_row",
                )
                .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if mode == "crash"
                    && std::fs::read_to_string(&log)
                        .unwrap()
                        .contains("ownership-checkpoint:pitr_restore_row")
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(mode == "fail" && status.success());
                    break;
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("restore child timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            println!(
                "restore {mode} child log:\n{}",
                std::fs::read_to_string(&log).unwrap()
            );
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                assert_eq!(
                    sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                    vec![
                        vec![Cell::Int(3), Cell::Int(30)],
                        vec![Cell::Int(4), Cell::Int(40)]
                    ]
                );
                sql(
                    &mut s,
                    &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
                );
                assert_eq!(
                    sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                    vec![
                        vec![Cell::Int(1), Cell::Int(10)],
                        vec![Cell::Int(2), Cell::Int(20)]
                    ]
                );
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
