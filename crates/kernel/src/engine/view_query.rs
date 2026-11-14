//! Expand stored views within the caller's catalog snapshot.
use super::*;
use crate::types::{Row, Schema};
use sqlparser::ast::{Query, SetExpr};
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum SecurityContext<'a> {
    Administrator,
    Session(&'a UserSessionIdentity),
    Definer(u64),
}

pub(super) fn select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    principal: Option<&UserSessionIdentity>,
    secondary_roles: bool,
) -> Result<(Reply, Schema)> {
    select_stream(
        query,
        view,
        context,
        cancel,
        prepare,
        true,
        None,
        principal,
        secondary_roles,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select_stream(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    principal: Option<&UserSessionIdentity>,
    secondary_roles: bool,
) -> Result<(Reply, Schema)> {
    let mut sink = sink;
    let Some(identity) = principal else {
        return execute(
            query,
            view,
            context,
            cancel,
            prepare,
            charge_result,
            sink,
            &mut HashSet::new(),
            SecurityContext::Administrator,
        );
    };
    // The same active role must authorize the entire invoker chain. Trying
    // each role separately also preserves DEFINER transitions further down.
    let source = match query.body.as_ref() {
        SetExpr::Select(select) => select
            .from
            .first()
            .map(|from| crate::schema::table_name(crate::sql::relation(from)?, context.database))
            .transpose()?,
        _ => None,
    };
    if secondary_roles
        && source
            .as_ref()
            .map(|name| crate::views::definition(view, name))
            .transpose()?
            .flatten()
            .is_some()
    {
        let mut candidates = vec![identity.clone()];
        if identity.role_id != roles::PUBLIC_ROLE_ID {
            candidates.push(roles::select(view, identity, "public", cancel)?);
        }
        candidates.extend(roles::direct_roles(view, identity, cancel)?);
        let command = crate::sql::Command::Select(query.clone(), 0);
        for candidate in &candidates {
            let attempt =
                roles::authorize(view, candidate, &command, context.database, false, cancel)
                    .and_then(|()| {
                        execute(
                            query,
                            view,
                            context,
                            cancel,
                            prepare,
                            charge_result,
                            sink.as_deref_mut(),
                            &mut HashSet::new(),
                            SecurityContext::Session(candidate),
                        )
                    });
            match attempt {
                Ok(reply) => return Ok(reply),
                Err(error) if error.code == 20101 && !error.fatal => (),
                Err(error) => return Err(error),
            }
        }
        return Err(roles::denied());
    }
    execute(
        query,
        view,
        context,
        cancel,
        prepare,
        charge_result,
        sink,
        &mut HashSet::new(),
        SecurityContext::Session(identity),
    )
}

fn same_columns(left: &Schema, right: &Schema) -> bool {
    left.fields.len() == right.fields.len()
        && left
            .fields
            .iter()
            .zip(&right.fields)
            .all(|(a, b)| a.name == b.name && a.kind == b.kind)
}

#[allow(clippy::too_many_arguments)]
fn execute(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    stack: &mut HashSet<String>,
    security: SecurityContext<'_>,
) -> Result<(Reply, Schema)> {
    check_cancel(cancel)?;
    if crate::sql::is_multi(query) {
        return Err(storage("invalid multi-source stored view query"));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("view query is not implemented"));
    };
    let source = select
        .from
        .first()
        .map(|from| crate::schema::table_name(crate::sql::relation(from)?, context.database))
        .transpose()?;
    let rows: Option<Vec<(String, Row)>> = if let Some(name) = &source {
        if let Some(definition) = crate::views::definition(view, name)? {
            // Stored definitions bind durable relations, never session aliases.
            let durable = view.without_temporary();
            let view = &durable;
            if stack.len() >= 32 || !stack.insert(name.clone()) {
                return Err(Error::unsupported("cyclic or excessively nested view"));
            }
            let command = crate::sql::compile_stored(&definition.sql, false)
                .map_err(|_| storage("invalid stored view query"))?;
            if prepare {
                // Validate stored SQL normally first so corruption stays fatal;
                // then check whether its expressions support preparation.
                crate::sql::compile_stored(&definition.sql, true)?;
            }
            let crate::sql::Command::Select(inner, 0) = command else {
                return Err(storage("invalid stored view query"));
            };
            let inner_context = EvalContext {
                database: &definition.database,
                exists_only: false,
                ..context
            };
            let security = if definition.invoker {
                security
            } else {
                definition
                    .role
                    .map_or(SecurityContext::Administrator, SecurityContext::Definer)
            };
            let inner_command = crate::sql::Command::Select(inner.clone(), 0);
            match security {
                SecurityContext::Administrator => (),
                SecurityContext::Session(identity) => roles::authorize(
                    view,
                    identity,
                    &inner_command,
                    &definition.database,
                    false,
                    cancel,
                )?,
                SecurityContext::Definer(role) => roles::authorize_view_definer(
                    view,
                    context.tenant,
                    role,
                    &inner_command,
                    &definition.database,
                    cancel,
                )?,
            }
            let (inner_reply, _) = execute(
                &inner,
                view,
                inner_context,
                cancel,
                prepare,
                true,
                None,
                stack,
                security,
            )?;
            let current = crate::views::schema(&inner, view, inner_context, cancel)?;
            if !same_columns(&view.schema(name)?, &current) {
                return Err(Error::unsupported(
                    "view definition no longer matches its source columns",
                ));
            }
            stack.remove(name);
            Some(
                inner_reply
                    .rows
                    .into_iter()
                    .map(|row| (String::new(), row))
                    .collect(),
            )
        } else if let Some(table) = view.virtual_system_table(name)? {
            view.check_system_table_visibility(name)?;
            Some(match table {
                crate::storage::SystemTable::User => system_catalog::users(view, cancel)?,
                crate::storage::SystemTable::Role => system_catalog::roles(view, cancel)?,
                crate::storage::SystemTable::Account => system_catalog::accounts(view, cancel)?,
                crate::storage::SystemTable::Database => relation_catalog::databases(view, cancel)?,
                crate::storage::SystemTable::Tables => relation_catalog::tables(view, cancel)?,
                crate::storage::SystemTable::Indexes => relation_catalog::indexes(view, cancel)?,
            })
        } else {
            let schema = view.schema(name).map_err(|error| {
                if error.code != 1146 {
                    return error;
                }
                let table = name
                    .rsplit_once('.')
                    .map_or(name.as_str(), |(_, table)| table);
                Error::new(
                    error.code,
                    error.state,
                    format!("SQL parser error: table \"{table}\" does not exist"),
                )
            })?;
            if schema.view {
                return Err(storage("missing view definition"));
            }
            None
        }
    } else {
        None
    };
    if rows.is_none() && source.is_some() {
        return crate::query::select_ordered(
            query,
            view,
            context,
            cancel,
            prepare,
            charge_result,
            sink,
        );
    }
    let (mut reply, schema) =
        crate::query::select(query, view, context, cancel, prepare, |_| Ok(rows))?;
    if let Some(sink) = sink {
        for row in std::mem::take(&mut reply.rows) {
            if !sink(row)? {
                break;
            }
        }
    }
    Ok((reply, schema))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
    }

    fn user(engine: &Arc<Engine>, name: &str) -> Session {
        let identity = engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session;
        engine.session_for_user(identity).unwrap()
    }

    fn denied(session: &mut Session, statement: &str) {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
    }

    #[test]
    fn view_roles_are_checked_in_the_read_snapshot_and_survive_restart() {
        let path = std::env::temp_dir().join(format!("mors-view-security-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "INSERT INTO d.t VALUES (42)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.t TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        sql(&mut maker, "CREATE VIEW d.v AS SELECT a FROM d.t");
        denied(&mut maker, "DROP VIEW d.v");
        sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.v").rows,
            vec![vec![Cell::Int(42)]]
        );
        denied(&mut reader, "SELECT * FROM d.t");
        sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM maker");
        denied(&mut reader, "SELECT * FROM d.v");
        denied(&mut reader, "SELECT * FROM d.v LIMIT 0");
        sql(&mut admin, "GRANT SELECT ON TABLE d.t TO maker");
        sql(&mut admin, "DROP USER m");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.v").rows,
            vec![vec![Cell::Int(42)]]
        );
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        let mut reader = user(&engine, "r");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.v").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "DROP ROLE maker");
        denied(&mut reader, "SELECT * FROM d.v");
        sql(&mut admin, "CREATE ROLE maker");
        sql(&mut admin, "GRANT SELECT ON TABLE d.t TO maker");
        denied(&mut reader, "SELECT * FROM d.v");
        drop((reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        denied(&mut reader, "SELECT * FROM d.v");
        drop((reader, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn view_and_table_wildcards_stay_separate_and_are_cleaned_up() {
        let path = std::env::temp_dir().join(format!("mors-view-scopes-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "INSERT INTO d.t VALUES (42)",
            "CREATE VIEW d.v AS SELECT a FROM d.t",
            "CREATE ROLE a,b",
            "CREATE USER ua IDENTIFIED BY 'synthetic' DEFAULT ROLE a",
            "CREATE USER ub IDENTIFIED BY 'synthetic' DEFAULT ROLE b",
            "GRANT SELECT ON TABLE d.* TO a",
            "GRANT SELECT ON VIEW d.* TO b",
        ] {
            sql(&mut admin, statement);
        }
        let mut a = user(&engine, "ua");
        let mut b = user(&engine, "ub");
        assert_eq!(
            sql(&mut a, "SELECT * FROM d.t").rows,
            vec![vec![Cell::Int(42)]]
        );
        denied(&mut a, "SELECT * FROM d.v");
        assert_eq!(
            sql(&mut b, "SELECT * FROM d.v").rows,
            vec![vec![Cell::Int(42)]]
        );
        denied(&mut b, "SELECT * FROM d.t");
        sql(&mut admin, "DROP DATABASE d");
        sql(&mut admin, "CREATE DATABASE d");
        sql(&mut admin, "CREATE VIEW d.v AS SELECT 1 AS a");
        denied(&mut b, "SELECT * FROM d.v");
        drop((a, b, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut b = user(&engine, "ub");
        denied(&mut b, "SELECT * FROM d.v");
        drop((b, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn view_creation_rolls_back_together_with_the_format_upgrade() {
        let path = std::env::temp_dir().join(format!("mors-view-rollback-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        sql(&mut admin, "SET autocommit = 0");
        sql(&mut admin, "CREATE VIEW default.v AS SELECT 1 AS a");
        sql(&mut admin, "ROLLBACK");
        assert!(
            admin
                .execute("SELECT * FROM default.v", &[], false)
                .is_err()
        );
        drop((admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        assert!(
            admin
                .execute("SELECT * FROM default.v", &[], false)
                .is_err()
        );
        drop((admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn invoker_views_keep_the_callers_permissions_across_nested_views_and_restart() {
        let path = std::env::temp_dir().join(format!("mors-view-invoker-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "INSERT INTO d.t VALUES (42)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "SET view_security_type = 'INVOKER'",
            "CREATE VIEW d.vi AS SELECT a FROM d.t",
            "CREATE VIEW d.vii AS SELECT a FROM d.vi",
            "SET view_security_type = 'DEFINER'",
            "CREATE VIEW d.vd AS SELECT a FROM d.t",
            "CREATE VIEW d.vdi AS SELECT a FROM d.vi",
            "GRANT SELECT ON VIEW d.vi TO reader",
            "GRANT SELECT ON VIEW d.vii TO reader",
            "GRANT SELECT ON VIEW d.vd TO reader",
            "GRANT SELECT ON VIEW d.vdi TO reader",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(&mut maker, "CREATE VIEW d.vm AS SELECT a FROM d.t");
        sql(&mut admin, "GRANT SELECT ON VIEW d.vm TO reader");
        assert_eq!(
            sql(&mut reader, "SELECT @@session.view_security_type").rows,
            vec![vec![Cell::Text("DEFINER".into())]]
        );
        denied(&mut reader, "SELECT * FROM d.vi");
        denied(&mut reader, "SELECT * FROM d.vii");
        denied(&mut reader, "SELECT * FROM d.vm");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vd").rows,
            vec![vec![Cell::Int(42)]]
        );
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vdi").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "GRANT SELECT ON TABLE d.t TO reader");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vii").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "DROP USER m");
        sql(&mut admin, "DROP ROLE maker");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vm").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "REVOKE SELECT ON VIEW d.vi FROM reader");
        denied(&mut reader, "SELECT * FROM d.vi");
        denied(&mut reader, "SELECT * FROM d.vii");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vdi").rows,
            vec![vec![Cell::Int(42)]]
        );
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.vm").rows,
            vec![vec![Cell::Int(42)]]
        );
        denied(&mut reader, "SELECT * FROM d.vii");
        drop((reader, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn secondary_role_must_cover_the_whole_invoker_chain() {
        let path = std::env::temp_dir().join(format!("mors-view-secondary-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "INSERT INTO d.t VALUES (42)",
            "SET view_security_type = 'INVOKER'",
            "CREATE VIEW d.v AS SELECT a FROM d.t",
            "CREATE VIEW d.nested AS SELECT a FROM d.v",
            "CREATE ROLE a,b",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE a",
            "GRANT b TO u",
            "GRANT SELECT ON VIEW d.v TO a",
            "GRANT SELECT ON VIEW d.nested TO a",
            "GRANT SELECT ON TABLE d.t TO b",
        ] {
            sql(&mut admin, statement);
        }
        let mut reader = user(&engine, "u");
        sql(&mut reader, "SET SECONDARY ROLE ALL");
        denied(&mut reader, "SELECT * FROM d.v");
        denied(&mut reader, "SELECT * FROM d.nested");
        sql(&mut admin, "GRANT SELECT ON TABLE d.t TO a");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.nested").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM a");
        denied(&mut reader, "SELECT * FROM d.nested");
        sql(&mut admin, "GRANT SELECT ON VIEW d.v TO b");
        sql(&mut admin, "GRANT SELECT ON VIEW d.nested TO b");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.nested").rows,
            vec![vec![Cell::Int(42)]]
        );
        sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM b");
        denied(&mut reader, "SELECT * FROM d.nested");
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn invoker_setting_is_session_scoped_and_rejects_invalid_values_without_changing() {
        let path = std::env::temp_dir().join(format!("mors-view-setting-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut one = engine.session();
        let mut two = engine.session();
        sql(&mut one, "SET view_security_type = 'invoker'");
        for bad in [
            "SET GLOBAL view_security_type = 'DEFINER'",
            "SET view_security_type = 'INVALID'",
        ] {
            assert!(one.execute(bad, &[], false).is_err());
        }
        assert_eq!(
            sql(&mut one, "SELECT @@session.view_security_type").rows,
            vec![vec![Cell::Text("INVOKER".into())]]
        );
        assert_eq!(
            sql(&mut two, "SELECT @@session.view_security_type").rows,
            vec![vec![Cell::Text("DEFINER".into())]]
        );
        sql(&mut one, "SET view_security_type = DEFAULT");
        assert_eq!(
            sql(&mut one, "SELECT @@view_security_type").rows,
            vec![vec![Cell::Text("DEFINER".into())]]
        );
        drop((one, two, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn dropping_one_tenant_does_not_remove_another_tenants_views() {
        let path = std::env::temp_dir().join(format!("mors-view-tenants-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut system = engine.session();
        for tenant in ["a", "b"] {
            sql(
                &mut system,
                &format!("CREATE ACCOUNT {tenant} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
            );
            let id = engine
                .internal_account_admin(tenant, "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut admin = engine.session_for_tenant(id).unwrap();
            sql(&mut admin, "CREATE ROLE r");
            sql(
                &mut admin,
                "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            );
            sql(&mut admin, "CREATE VIEW default.v AS SELECT 1 AS a");
            sql(&mut admin, "GRANT SELECT ON VIEW default.v TO r");
        }
        sql(&mut system, "DROP ACCOUNT a");
        drop((system, engine));
        let engine = Engine::open(&path).unwrap();
        let identity = engine
            .internal_account_user("b", "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert_eq!(
            sql(&mut user, "SELECT * FROM default.v").rows,
            vec![vec![Cell::Int(1)]]
        );
        drop((user, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn corrupt_view_metadata_fails_closed_on_reopen() {
        use redb::{Database, TableDefinition};
        const DEFINITIONS: TableDefinition<&str, &[u8]> =
            TableDefinition::new("view_definitions_v1");
        const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("view_select_grants_v1");
        for damage in [
            "missing",
            "bad_json",
            "bad_sql",
            "unknown_role",
            "missing_grants",
            "old_version",
            "invoker_in_v34",
            "orphan_grant",
        ] {
            let path = std::env::temp_dir()
                .join(format!("mors-view-corrupt-{}-{damage}", std::process::id()));
            let engine = Engine::open(&path).unwrap();
            let mut admin = engine.session();
            if damage == "invoker_in_v34" {
                sql(&mut admin, "SET view_security_type = 'INVOKER'");
            }
            sql(&mut admin, "CREATE VIEW default.v AS SELECT 1 AS a");
            drop((admin, engine));
            let db = Database::create(path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match damage {
                "missing" => {
                    tx.open_table(DEFINITIONS)
                        .unwrap()
                        .remove("default.v")
                        .unwrap();
                }
                "bad_json" => {
                    tx.open_table(DEFINITIONS)
                        .unwrap()
                        .insert("default.v", &b"{"[..])
                        .unwrap();
                }
                "bad_sql" => {
                    tx.open_table(DEFINITIONS)
                        .unwrap()
                        .insert(
                            "default.v",
                            &br#"{"sql":"SELEC broken","database":"default"}"#[..],
                        )
                        .unwrap();
                }
                "unknown_role" => {
                    tx.open_table(DEFINITIONS)
                        .unwrap()
                        .insert(
                            "default.v",
                            &br#"{"sql":"SELECT 1 AS a","database":"default","role":123}"#[..],
                        )
                        .unwrap();
                }
                "missing_grants" => {
                    tx.delete_table(GRANTS).unwrap();
                }
                "old_version" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 33)
                        .unwrap();
                }
                "invoker_in_v34" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 34)
                        .unwrap();
                }
                "orphan_grant" => {
                    tx.open_table(GRANTS)
                        .unwrap()
                        .insert("default.missing/ffffffffffffffff", 1)
                        .unwrap();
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
