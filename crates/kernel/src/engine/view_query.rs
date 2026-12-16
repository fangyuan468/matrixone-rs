//! Expand stored views within the caller's catalog snapshot.
use super::*;
use crate::types::{Row, Schema};
use sqlparser::ast::{Query, SetExpr};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) enum SecurityContext<'a> {
    Administrator,
    Session(&'a UserSessionIdentity),
    Definer(u64),
}

pub(super) fn session_security(session: &Session) -> SecurityContext<'_> {
    session
        .principal
        .as_ref()
        .map_or(SecurityContext::Administrator, SecurityContext::Session)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_view_leaf(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    security: SecurityContext<'_>,
) -> Result<(Reply, Schema)> {
    execute(
        session,
        query,
        view,
        &session.engine.sequences,
        context,
        &session.cancel,
        prepare,
        charge_result,
        sink,
        &mut HashSet::new(),
        security,
    )
}

pub(super) fn select(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    select_stream(
        session,
        query,
        view,
        &session.engine.sequences,
        context,
        &session.cancel,
        prepare,
        true,
        None,
        session.principal.as_ref(),
        session.secondary_roles,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select_stream(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    sequences: &Sequences,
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
            session,
            query,
            view,
            sequences,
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
                            session,
                            query,
                            view,
                            sequences,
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
        session,
        query,
        view,
        sequences,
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
    session: &Session,
    query: &Query,
    view: &View<'_>,
    sequences: &Sequences,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    stack: &mut HashSet<String>,
    security: SecurityContext<'_>,
) -> Result<(Reply, Schema)> {
    check_cancel(cancel)?;
    if crate::sql::has_derived_source(query) {
        authorize_derived_sources(view, query, context, cancel, security, &mut HashSet::new())?;
        return context
            .subqueries
            .ok_or_else(|| Error::unsupported("view execution context required"))?
            .select_view_derived(query, context, prepare, charge_result, sink);
    }
    if crate::sql::is_multi(query) {
        for source in crate::sql::sources(query)? {
            let name = crate::schema::table_name(crate::sql::relation(&source)?, context.database)?;
            view.check_system_table_visibility(&name)?;
            if view.schema(&name)?.view {
                return Err(Error::unsupported(
                    "multi-source views over views are not implemented",
                ));
            }
            authorize_source(view, source, context, cancel, security)?;
        }
        return crate::execute::route::Route::select_general_for_caller(
            query,
            view,
            Some(sequences),
            context,
            cancel,
            prepare,
            sink,
        )?
        .ok_or_else(|| Error::unsupported("multi-source view query is not implemented"));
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
            if context.lock_trace.is_some() {
                select_lock::check_query(&inner, false)?;
            }
            if crate::bind::has_subquery(&inner) || crate::sql::has_derived(&inner) {
                crate::views::validate_dependencies(
                    &inner,
                    view,
                    &definition.database,
                    name,
                    cancel,
                )?;
            }
            let inner_context = EvalContext {
                database: &definition.database,
                exists_only: false,
                outer: None,
                scope_columns: None,
                ..context
            };
            let security = if definition.invoker {
                security
            } else {
                definition
                    .role
                    .map_or(SecurityContext::Administrator, SecurityContext::Definer)
            };
            if let Some(source) = &definition.source {
                let checks = crate::sql::cte_check_queries(source)
                    .map_err(|_| storage("invalid stored view CTE declaration"))?;
                if !checks.is_empty() {
                    let cte_subqueries = subquery::Execution::for_view_security(
                        session,
                        view,
                        inner_context,
                        security,
                    );
                    let cte_context = EvalContext {
                        subqueries: Some(&cte_subqueries),
                        ..inner_context
                    };
                    for check in &checks {
                        authorize_derived_sources(
                            view,
                            check,
                            cte_context,
                            cancel,
                            security,
                            &mut HashSet::new(),
                        )?;
                        derived_query::select(session, check, view, cte_context, true)?;
                    }
                }
            }
            let inner_command = crate::sql::Command::Select(inner.clone(), 0);
            if crate::sql::has_derived(&inner) {
                authorize_derived_sources(
                    view,
                    &inner,
                    inner_context,
                    cancel,
                    security,
                    &mut HashSet::new(),
                )?;
            } else {
                authorize_subqueries(view, &inner, inner_context, cancel, security)?;
            }
            let subqueries =
                subquery::Execution::for_view_security(session, view, inner_context, security);
            let inner_context = EvalContext {
                subqueries: Some(&subqueries),
                ..inner_context
            };
            if !crate::sql::is_multi(&inner) && !crate::sql::has_derived_source(&inner) {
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
            }
            let (inner_reply, _) = execute(
                session,
                &inner,
                view,
                sequences,
                inner_context,
                cancel,
                prepare,
                true,
                None,
                stack,
                security,
            )?;
            let current = if definition.bound {
                crate::views::bound_schema(&inner, view, inner_context, cancel)?
            } else {
                crate::views::schema(&inner, view, inner_context, cancel)?
            };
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
                    .map(|row| {
                        crate::row_identity::take_key(row, !prepare && context.lock_trace.is_some())
                    })
                    .collect::<Result<_>>()?,
            )
        } else if view.virtual_system_table(name)?.is_some() {
            if context.lock_trace.is_some() {
                return Err(crate::row_identity::unsupported());
            }
            if prepare {
                None
            } else {
                virtual_system_rows(view, name, sequences, cancel)?
            }
        } else {
            let schema = view.schema(name).map_err(|error| {
                if error.code == 1049 {
                    let database = name.split_once('.').map_or("", |(database, _)| database);
                    return Error::new(
                        error.code,
                        error.state,
                        format!("Unknown database {database}"),
                    );
                }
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

fn authorize_subqueries(
    view: &View<'_>,
    query: &Query,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    security: SecurityContext<'_>,
) -> Result<()> {
    for inner in crate::views::predicate_subqueries(query)? {
        for source in crate::sql::sources(&inner)? {
            authorize_source(view, source, context, cancel, security)?;
        }
    }
    Ok(())
}

fn authorize_source(
    view: &View<'_>,
    source: sqlparser::ast::TableWithJoins,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    security: SecurityContext<'_>,
) -> Result<()> {
    let mut select = crate::sql::empty_select();
    select.from.push(source);
    let query = crate::sql::bare_query(SetExpr::Select(Box::new(select)));
    let command = crate::sql::Command::Select(query, 0);
    match security {
        SecurityContext::Administrator => Ok(()),
        SecurityContext::Session(identity) => {
            roles::authorize(view, identity, &command, context.database, false, cancel)
        }
        SecurityContext::Definer(role) => roles::authorize_view_definer(
            view,
            context.tenant,
            role,
            &command,
            context.database,
            cancel,
        ),
    }
}

fn authorize_derived_sources(
    view: &View<'_>,
    query: &Query,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    security: SecurityContext<'_>,
    stack: &mut HashSet<String>,
) -> Result<()> {
    for source in crate::views::derived_sources(query)? {
        check_cancel(cancel)?;
        let name = crate::schema::table_name(crate::sql::relation(&source)?, context.database)?;
        authorize_source(view, source, context, cancel, security)?;
        if let Some(definition) = crate::views::definition(view, &name)? {
            if stack.len() >= 32 || !stack.insert(name.clone()) {
                return Err(Error::unsupported("cyclic or excessively nested view"));
            }
            let crate::sql::Command::Select(inner, 0) =
                crate::sql::compile_stored(&definition.sql, false)
                    .map_err(|_| storage("invalid stored view query"))?
            else {
                return Err(storage("invalid stored view query"));
            };
            let inner_security = if definition.invoker {
                security
            } else {
                definition
                    .role
                    .map_or(SecurityContext::Administrator, SecurityContext::Definer)
            };
            let inner_context = EvalContext {
                database: &definition.database,
                ..context
            };
            authorize_derived_sources(view, &inner, inner_context, cancel, inner_security, stack)?;
            stack.remove(&name);
        }
    }
    Ok(())
}

pub(super) fn authorize_create_subqueries(
    session: &Session,
    view: &View<'_>,
    query: &Query,
    context: EvalContext<'_>,
) -> Result<()> {
    if crate::sql::has_derived(query) {
        let durable = view.without_temporary();
        return authorize_derived_sources(
            &durable,
            query,
            context,
            &session.cancel,
            session_security(session),
            &mut HashSet::new(),
        );
    }
    if !crate::bind::has_subquery(query) && !crate::sql::is_multi(query) {
        return Ok(());
    }
    let durable = view.without_temporary();
    let security = session
        .principal
        .as_ref()
        .map_or(SecurityContext::Administrator, SecurityContext::Session);
    authorize_subqueries(&durable, query, context, &session.cancel, security)?;
    for source in crate::sql::sources(query)? {
        authorize_source(&durable, source, context, &session.cancel, security)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_views_use_normal_binding_and_view_security() {
        let path = std::env::temp_dir().join(format!("mors-view-derived-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.a (id INT)",
            "CREATE TABLE d.b (id INT, v INT)",
            "INSERT INTO d.a VALUES (1), (2), (3)",
            "INSERT INTO d.b VALUES (1, 5), (1, 7), (2, 9)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.a TO maker",
            "GRANT SELECT ON TABLE d.b TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        let queries = [
            "SELECT x.id, x.v FROM (SELECT id, v FROM d.b) x WHERE x.v > 5",
            "SELECT a.id, x.total FROM d.a a LEFT JOIN (SELECT id, SUM(v) AS total FROM d.b GROUP BY id) x ON a.id = x.id",
            "SELECT a.id FROM d.a a WHERE EXISTS (SELECT x.id FROM (SELECT id FROM d.b) x WHERE x.id = a.id)",
            "SELECT x.id FROM (SELECT id FROM d.a UNION SELECT id FROM d.b) x",
        ];
        let mut expected = Vec::new();
        for (index, query) in queries.iter().enumerate() {
            let rows = sql(&mut admin, query).rows;
            maker
                .execute(&format!("CREATE VIEW d.dv{index} AS {query}"), &[], true)
                .unwrap();
            sql(&mut maker, &format!("CREATE VIEW d.dv{index} AS {query}"));
            sql(
                &mut admin,
                &format!("GRANT SELECT ON VIEW d.dv{index} TO reader"),
            );
            assert_eq!(
                sql(&mut reader, &format!("SELECT * FROM d.dv{index}")).rows,
                rows
            );
            reader
                .execute(&format!("SELECT * FROM d.dv{index}"), &[], true)
                .unwrap();
            expected.push(rows);
        }
        for prepare in [true, false] {
            assert!(
                maker
                    .execute(
                        "CREATE VIEW d.hidden AS SELECT b.id FROM (SELECT id FROM d.b b) x",
                        &[],
                        prepare
                    )
                    .is_err()
            );
            assert!(maker.execute("CREATE VIEW d.lateral AS SELECT a.id FROM d.a a JOIN (SELECT id FROM d.b WHERE d.b.id = a.id) x ON a.id = x.id", &[], prepare).is_err());
        }
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(&mut maker, &format!("CREATE VIEW d.di AS {}", queries[1]));
        sql(&mut admin, "GRANT SELECT ON VIEW d.di TO reader");
        sql(&mut admin, "GRANT SELECT ON TABLE d.a TO reader");
        denied(&mut reader, "SELECT * FROM d.di");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO reader");
        assert_eq!(sql(&mut reader, "SELECT * FROM d.di").rows, expected[1]);
        for statement in [
            "CREATE ROLE partial_view, partial_table",
            "CREATE USER split IDENTIFIED BY 'synthetic' DEFAULT ROLE partial_view",
            "GRANT partial_table TO split",
            "GRANT SELECT ON VIEW d.di TO partial_view",
            "GRANT SELECT ON TABLE d.a TO partial_view",
            "GRANT SELECT ON TABLE d.b TO partial_table",
        ] {
            sql(&mut admin, statement);
        }
        let mut split = user(&engine, "split");
        sql(&mut split, "SET SECONDARY ROLE ALL");
        denied(&mut split, "SELECT * FROM d.di");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO partial_view");
        assert_eq!(sql(&mut split, "SELECT * FROM d.di").rows, expected[1]);
        drop(split);
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM maker");
        denied(&mut reader, "SELECT * FROM d.dv1");
        for prepare in [true, false] {
            assert!(
                maker
                    .execute(
                        &format!("CREATE VIEW d.no_access AS {}", queries[0]),
                        &[],
                        prepare
                    )
                    .is_err()
            );
        }
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO maker");
        sql(&mut maker, "SET view_security_type = 'DEFINER'");
        sql(
            &mut maker,
            "CREATE VIEW d.base_view AS SELECT id, v FROM d.b",
        );
        sql(&mut admin, "GRANT SELECT ON VIEW d.base_view TO maker");
        sql(&mut admin, "GRANT SELECT ON VIEW d.base_view TO reader");
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(
            &mut maker,
            "CREATE VIEW d.nested AS SELECT x.id, x.v FROM (SELECT id, v FROM d.base_view) x",
        );
        sql(&mut admin, "GRANT SELECT ON VIEW d.nested TO reader");
        let nested = sql(&mut reader, "SELECT * FROM d.nested").rows;
        assert_eq!(nested.len(), 3);
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM maker");
        denied(&mut reader, "SELECT * FROM d.nested");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO maker");
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        for (index, rows) in expected.iter().enumerate() {
            assert_eq!(
                &sql(&mut reader, &format!("SELECT * FROM d.dv{index}")).rows,
                rows
            );
        }
        assert_eq!(sql(&mut reader, "SELECT * FROM d.nested").rows, nested);
        let mut admin = engine.session();
        sql(&mut admin, "CREATE TEMPORARY TABLE d.b (id INT, v INT)");
        assert_eq!(sql(&mut admin, "SELECT * FROM d.dv0").rows, expected[0]);
        assert!(
            admin
                .execute(
                    &format!("CREATE VIEW d.shadowed AS {}", queries[0]),
                    &[],
                    false
                )
                .is_err()
        );
        drop(admin);
        let mut admin = engine.session();
        sql(&mut admin, "DROP TABLE d.b");
        assert!(reader.execute("SELECT * FROM d.dv0", &[], false).is_err());
        assert!(
            reader
                .execute("SELECT * FROM d.nested", &[], false)
                .is_err()
        );
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }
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
    fn joined_view_security_at_bind_and_execution() {
        let path =
            std::env::temp_dir().join(format!("mors-joined-view-acl-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for stmt in [
            "CREATE DATABASE d",
            "CREATE TABLE d.src(id INT,v INT)",
            "INSERT INTO d.src VALUES(1,42)",
            "CREATE TABLE d.dst(id INT PRIMARY KEY,v INT)",
            "INSERT INTO d.dst VALUES(1,0)",
            "CREATE ROLE reader",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT SELECT ON TABLE d.dst TO reader",
            "GRANT UPDATE ON TABLE d.dst TO reader",
            "GRANT DELETE ON TABLE d.dst TO reader",
            "SET view_security_type='INVOKER'",
            "CREATE VIEW d.vi AS SELECT id,v AS n FROM d.src",
            "CREATE VIEW d.nested AS SELECT id,n FROM d.vi",
            "SET view_security_type='DEFINER'",
            "CREATE VIEW d.vd AS SELECT id,n FROM d.vi",
            "GRANT SELECT ON VIEW d.vi TO reader",
            "GRANT SELECT ON VIEW d.nested TO reader",
            "GRANT SELECT ON VIEW d.vd TO reader",
        ] {
            sql(&mut admin, stmt);
        }
        let mut reader = user(&engine, "r");
        for source in ["vd", "nested"] {
            let join = format!("d.dst a JOIN d.{source} b ON a.id=b.id");
            let update = format!("UPDATE {join} SET a.v=b.n");
            let delete = format!("DELETE a FROM {join} WHERE b.n=42");
            if source == "nested" {
                for q in [
                    update.as_str(),
                    delete.as_str(),
                    "SELECT a.id FROM d.dst a JOIN (SELECT id FROM d.nested) b ON a.id=b.id",
                ] {
                    for prepare in [true, false] {
                        let e = reader.execute(q, &[], prepare).unwrap_err();
                        assert_eq!(
                            (e.code, e.state, e.message),
                            (20101, "HY000", roles::denied().message)
                        );
                        assert_eq!(
                            sql(&mut admin, "SELECT * FROM d.dst").rows,
                            [[Cell::Int(1), Cell::Int(0)]]
                        );
                    }
                }
                sql(&mut admin, "GRANT SELECT ON TABLE d.src TO reader");
            }
            sql(&mut reader, "BEGIN");
            for q in [&update, &delete] {
                reader.execute(q, &[], true).unwrap();
                assert_eq!(sql(&mut reader, q).affected, 1);
                if q == &update {
                    assert_eq!(
                        sql(&mut reader, "SELECT v FROM d.dst").rows,
                        [[Cell::Int(42)]]
                    );
                }
            }
            sql(&mut reader, "ROLLBACK");
            assert_eq!(
                sql(&mut admin, "SELECT * FROM d.dst").rows,
                [[Cell::Int(1), Cell::Int(0)]]
            );
        }
        drop(reader);
        drop(admin);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn multi_source_scalar_views_check_each_source_and_reopen() {
        let path =
            std::env::temp_dir().join(format!("mors-view-multi-scalar-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.a (id INT, v INT)",
            "CREATE TABLE d.b (id INT)",
            "CREATE TABLE d.c (id INT, v INT)",
            "CREATE TABLE d.e (id INT)",
            "INSERT INTO d.a VALUES (1,4),(2,5),(3,7),(4,NULL)",
            "INSERT INTO d.b VALUES (1),(2),(3),(4)",
            "INSERT INTO d.c VALUES (1,4),(1,8),(2,NULL),(4,NULL)",
            "INSERT INTO d.e VALUES (1),(2),(4)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.a TO maker",
            "GRANT SELECT ON TABLE d.b TO maker",
            "GRANT SELECT ON TABLE d.c TO maker",
            "GRANT SELECT ON TABLE d.e TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        let queries = [
            "SELECT a.id,a.v FROM d.a a,d.b b WHERE a.id=b.id AND (a.v=(SELECT MIN(c.v) FROM d.c c,d.e e WHERE c.id=e.id AND e.id=b.id) OR a.v IS NULL)",
            "SELECT a.id,a.v FROM d.a a JOIN d.b b ON a.id=b.id WHERE a.v=(SELECT MIN(c.v) FROM d.c c JOIN d.e e ON c.id=e.id WHERE e.id=b.id)",
            "SELECT a.id,a.v FROM d.a a,d.b b WHERE a.id=b.id AND a.v=(SELECT MIN(b.v) FROM d.c b JOIN d.e e ON b.id=e.id WHERE e.id=a.id)",
        ];
        let mut expected = Vec::new();
        for (i, query) in queries.iter().enumerate() {
            let rows = sql(&mut admin, query).rows;
            assert!(!rows.is_empty());
            sql(&mut maker, &format!("CREATE VIEW d.v{i} AS {query}"));
            sql(
                &mut admin,
                &format!("GRANT SELECT ON VIEW d.v{i} TO reader"),
            );
            assert_eq!(
                sql(&mut reader, &format!("SELECT * FROM d.v{i}")).rows,
                rows
            );
            reader
                .execute(&format!("SELECT * FROM d.v{i}"), &[], true)
                .unwrap();
            expected.push(rows);
        }
        for table in ["a", "b", "c", "e"] {
            sql(
                &mut admin,
                &format!("REVOKE SELECT ON TABLE d.{table} FROM maker"),
            );
            for i in 0..queries.len() {
                denied(&mut reader, &format!("SELECT * FROM d.v{i}"));
            }
            assert!(
                maker
                    .execute(
                        &format!("CREATE VIEW d.denied AS {}", queries[0]),
                        &[],
                        false
                    )
                    .is_err()
            );
            sql(
                &mut admin,
                &format!("GRANT SELECT ON TABLE d.{table} TO maker"),
            );
        }
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(&mut maker, &format!("CREATE VIEW d.vi AS {}", queries[0]));
        sql(&mut admin, "GRANT SELECT ON VIEW d.vi TO reader");
        for table in ["a", "b", "c", "e"] {
            sql(
                &mut admin,
                &format!("GRANT SELECT ON TABLE d.{table} TO reader"),
            );
        }
        assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected[0]);
        for table in ["a", "b", "c", "e"] {
            sql(
                &mut admin,
                &format!("REVOKE SELECT ON TABLE d.{table} FROM reader"),
            );
            denied(&mut reader, "SELECT * FROM d.vi");
            sql(
                &mut admin,
                &format!("GRANT SELECT ON TABLE d.{table} TO reader"),
            );
        }
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        for (i, rows) in expected.iter().enumerate() {
            assert_eq!(
                &sql(&mut reader, &format!("SELECT * FROM d.v{i}")).rows,
                rows
            );
            reader
                .execute(&format!("SELECT * FROM d.v{i}"), &[], true)
                .unwrap();
        }
        assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected[0]);
        let mut admin = engine.session();
        sql(&mut admin, "CREATE TEMPORARY TABLE d.c (id INT, v INT)");
        sql(&mut admin, "INSERT INTO d.c VALUES (1,99)");
        assert_eq!(sql(&mut admin, "SELECT * FROM d.v0").rows, expected[0]);
        drop(admin);
        drop((reader, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn scalar_subquery_views_authorize_and_reopen() {
        let path = std::env::temp_dir().join(format!("mors-view-scalar-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.a (id INT, v INT)",
            "CREATE TABLE d.b (id INT, v INT)",
            "INSERT INTO d.a VALUES (1, 4), (1, 7), (2, 3), (3, 8), (4, NULL)",
            "INSERT INTO d.b VALUES (1, 4), (1, 7), (2, 3), (3, NULL)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.a TO maker",
            "GRANT SELECT ON TABLE d.b TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        let queries = [
            "SELECT a.id, a.v FROM d.a a WHERE a.v = (SELECT MIN(b.v) FROM d.b b WHERE b.id = a.id)",
            "SELECT a.id, a.v FROM d.a a WHERE a.v = (SELECT MAX(b.v) FROM d.b b WHERE b.id = a.id)",
            "SELECT a.id, a.v FROM d.a a WHERE a.v = (SELECT MIN(b.v) FROM d.b b)",
            "SELECT x.id, x.v FROM d.a x WHERE x.v = (SELECT MIN(x.v) FROM d.b x)",
            "SELECT a.id, a.v FROM d.a a WHERE a.v <> (SELECT MIN(b.v) FROM d.b b WHERE b.id = a.id) OR a.v IS NULL",
        ];
        let mut expected = Vec::new();
        for (index, query) in queries.iter().enumerate() {
            let rows = sql(&mut admin, query).rows;
            assert!(!rows.is_empty());
            sql(&mut maker, &format!("CREATE VIEW d.v{index} AS {query}"));
            sql(
                &mut admin,
                &format!("GRANT SELECT ON VIEW d.v{index} TO reader"),
            );
            assert_eq!(
                sql(&mut reader, &format!("SELECT * FROM d.v{index}")).rows,
                rows
            );
            reader
                .execute(&format!("SELECT * FROM d.v{index}"), &[], true)
                .unwrap();
            expected.push(rows);
        }
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(&mut maker, &format!("CREATE VIEW d.vi AS {}", queries[0]));
        sql(&mut admin, "GRANT SELECT ON VIEW d.vi TO reader");
        denied(&mut reader, "SELECT * FROM d.vi");
        sql(&mut admin, "GRANT SELECT ON TABLE d.a TO reader");
        denied(&mut reader, "SELECT * FROM d.vi");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO reader");
        assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected[0]);
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM reader");
        denied(&mut reader, "SELECT * FROM d.vi");
        let unsupported = "CREATE VIEW d.bad1 AS SELECT (SELECT MIN(v) FROM d.b) AS v FROM d.a";
        assert!(
            admin.execute(unsupported, &[], false).is_err(),
            "{unsupported}"
        );
        let many = "SELECT a.id FROM d.a a WHERE a.v = (SELECT b.v FROM d.b b)";
        sql(&mut admin, &format!("CREATE VIEW d.too_many AS {many}"));
        assert!(admin.execute(many, &[], false).is_err());
        assert!(
            admin
                .execute("SELECT * FROM d.too_many", &[], false)
                .is_err()
        );
        // An invoker with both table grants must not substitute for the definer.
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO reader");
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM maker");
        for index in 0..queries.len() {
            denied(&mut reader, &format!("SELECT * FROM d.v{index}"));
        }
        assert!(
            maker
                .execute(
                    &format!("CREATE VIEW d.denied AS {}", queries[0]),
                    &[],
                    false
                )
                .is_err()
        );
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO maker");
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        for (index, rows) in expected.iter().enumerate() {
            assert_eq!(
                &sql(&mut reader, &format!("SELECT * FROM d.v{index}")).rows,
                rows
            );
        }
        let mut admin = engine.session();
        sql(&mut admin, "CREATE TEMPORARY TABLE d.b (id INT, v INT)");
        sql(&mut admin, "INSERT INTO d.b VALUES (1, 99)");
        assert_eq!(sql(&mut admin, "SELECT * FROM d.v0").rows, expected[0]);
        drop(admin);
        let mut admin = engine.session();
        sql(&mut admin, "DROP TABLE d.b");
        sql(&mut admin, "CREATE VIEW d.b AS SELECT id, v FROM d.a");
        assert!(reader.execute("SELECT * FROM d.v0", &[], false).is_err());
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn predicate_subquery_views_match_select_and_enforce_security_after_restart() {
        let path = std::env::temp_dir().join(format!("mors-view-predicate-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.a (id INT, v INT)",
            "CREATE TABLE d.b (id INT, v INT)",
            "CREATE TABLE d.empty (id INT)",
            "INSERT INTO d.a VALUES (1, 10), (2, 20), (3, NULL), (NULL, 40)",
            "INSERT INTO d.b VALUES (1, 10), (1, 10), (NULL, 20)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.a TO maker",
            "GRANT SELECT ON TABLE d.b TO maker",
            "GRANT SELECT ON TABLE d.empty TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        let queries = [
            "SELECT a.id FROM d.a a WHERE EXISTS (SELECT b.id FROM d.b b WHERE b.id = a.id)",
            "SELECT a.id FROM d.a a WHERE NOT EXISTS (SELECT b.id FROM d.b b WHERE b.id = a.id)",
            "SELECT a.id FROM d.a a WHERE a.id IN (SELECT b.id FROM d.b b)",
            "SELECT a.id FROM d.a a WHERE a.id NOT IN (SELECT b.id FROM d.b b)",
            "SELECT a.id FROM d.a a WHERE a.id NOT IN (SELECT e.id FROM d.empty e)",
            "SELECT x.id FROM d.a x WHERE EXISTS (SELECT x.id FROM d.b x WHERE x.id = 1)",
            "SELECT a.id FROM d.a a WHERE EXISTS (SELECT b.id FROM d.b b WHERE b.id = a.id AND NOT EXISTS (SELECT e.id FROM d.empty e WHERE e.id = b.id))",
        ];
        let mut expected = Vec::new();
        for (index, query) in queries.iter().enumerate() {
            let rows = sql(&mut admin, query).rows;
            maker
                .execute(&format!("CREATE VIEW d.p{index} AS {query}"), &[], true)
                .unwrap();
            sql(&mut maker, &format!("CREATE VIEW d.p{index} AS {query}"));
            sql(
                &mut admin,
                &format!("GRANT SELECT ON VIEW d.p{index} TO reader"),
            );
            assert_eq!(
                sql(&mut reader, &format!("SELECT * FROM d.p{index}")).rows,
                rows
            );
            reader
                .execute(&format!("SELECT * FROM d.p{index}"), &[], true)
                .unwrap();
            expected.push(rows);
        }
        assert!(expected[3].is_empty());
        assert_eq!(expected[4].len(), 4);
        sql(&mut maker, "SET view_security_type = 'INVOKER'");
        sql(&mut maker, &format!("CREATE VIEW d.pi AS {}", queries[0]));
        sql(&mut admin, "GRANT SELECT ON VIEW d.pi TO reader");
        sql(&mut admin, "GRANT SELECT ON TABLE d.a TO reader");
        denied(&mut reader, "SELECT * FROM d.pi");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO reader");
        assert_eq!(sql(&mut reader, "SELECT * FROM d.pi").rows, expected[0]);
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM maker");
        denied(&mut reader, "SELECT * FROM d.p0");
        assert!(
            maker
                .execute(
                    &format!("CREATE VIEW d.p_missing AS {}", queries[0]),
                    &[],
                    true
                )
                .is_err()
        );
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO maker");
        sql(&mut admin, "REVOKE SELECT ON TABLE d.empty FROM maker");
        denied(&mut reader, "SELECT * FROM d.p6");
        sql(&mut admin, "GRANT SELECT ON TABLE d.empty TO maker");
        sql(&mut admin, "SET view_security_type = 'INVOKER'");
        sql(
            &mut admin,
            "CREATE VIEW d.outer_invoker AS SELECT id FROM d.p0",
        );
        sql(&mut admin, "GRANT SELECT ON VIEW d.outer_invoker TO reader");
        assert_eq!(
            sql(&mut reader, "SELECT * FROM d.outer_invoker").rows,
            expected[0]
        );
        sql(&mut admin, "REVOKE SELECT ON VIEW d.p0 FROM reader");
        denied(&mut reader, "SELECT * FROM d.outer_invoker");
        sql(&mut admin, "GRANT SELECT ON VIEW d.p0 TO reader");
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut reader = user(&engine, "r");
        for (index, rows) in expected.iter().enumerate() {
            assert_eq!(
                &sql(&mut reader, &format!("SELECT * FROM d.p{index}")).rows,
                rows
            );
        }
        let mut admin = engine.session();
        sql(&mut admin, "CREATE TEMPORARY TABLE d.b (id INT, v INT)");
        assert_eq!(sql(&mut admin, "SELECT * FROM d.p0").rows, expected[0]);
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bound_aggregate_view_rebinds_after_restart_and_checks_dependencies_and_acl() {
        let path = std::env::temp_dir().join(format!("mors-bound-view-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT, dt DATE)",
            "INSERT INTO d.t VALUES (2, '1998-01-01'), (3, '2000-01-01')",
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
        let select = "SELECT sum(a) AS total, count(*) AS n FROM d.t WHERE dt <= date '1998-12-01' - interval '112' day";
        sql(&mut maker, &format!("CREATE VIEW d.v AS {select}"));
        sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
        let expected = sql(&mut admin, select);
        let actual = sql(&mut reader, "SELECT * FROM d.v");
        assert_eq!(actual.rows, expected.rows);
        assert!(!actual.rows.is_empty());
        sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM maker");
        denied(&mut reader, "SELECT * FROM d.v");
        sql(&mut admin, "GRANT SELECT ON TABLE d.t TO maker");
        assert!(
            admin
                .execute(
                    "CREATE VIEW d.missing AS SELECT sum(a) AS s FROM d.absent",
                    &[],
                    false
                )
                .is_err()
        );
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        let mut reader = user(&engine, "r");
        let reopened = sql(&mut reader, "SELECT * FROM d.v");
        assert_eq!(reopened.rows, expected.rows);
        assert!(same_columns(
            reopened.result_schema.as_ref().unwrap(),
            actual.result_schema.as_ref().unwrap(),
        ));
        sql(&mut admin, "DROP TABLE d.t");
        assert!(reader.execute("SELECT * FROM d.v", &[], false).is_err());
        assert!(
            admin
                .execute("CREATE VIEW d.t AS SELECT * FROM d.v", &[], false)
                .is_err()
        );
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bound_view_format_coexists_with_fulltext_and_branches_in_both_upgrade_orders() {
        use crate::kv::ReadableTable;

        for view_first in [false, true] {
            let path = std::env::temp_dir().join(format!(
                "mors-view-format-{}-{view_first}",
                std::process::id()
            ));
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(
                &mut session,
                "CREATE TABLE source(id INT PRIMARY KEY, v INT)",
            );
            sql(&mut session, "INSERT INTO source VALUES (1, 10)");
            sql(
                &mut session,
                "CREATE TABLE documents(id INT PRIMARY KEY, body TEXT)",
            );
            let query = "SELECT sum(v) AS total FROM source WHERE id = 1";
            let view = format!("CREATE VIEW totals AS {query}");
            if view_first {
                sql(&mut session, &view);
            }
            sql(
                &mut session,
                "CREATE FULLTEXT INDEX search ON documents(body)",
            );
            sql(&mut session, "DATA BRANCH CREATE TABLE child FROM source");
            if !view_first {
                sql(&mut session, &view);
            }
            drop((session, engine));
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            assert_eq!(
                sql(&mut session, "SELECT * FROM totals").rows,
                sql(&mut session, query).rows
            );
            assert_eq!(
                sql(&mut session, "SELECT v FROM child").rows,
                vec![vec![Cell::Int(10)]]
            );
            let tx = engine.db.begin_write().unwrap();
            let format = tx.open_table(crate::storage::FORMAT).unwrap();
            assert_eq!(
                format.get("version").unwrap().unwrap().value(),
                crate::storage::STORAGE_FORMAT_VERSION
            );
            drop(format);
            tx.abort().unwrap();
            drop((session, engine));
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn bound_join_view_checks_every_source_after_restart() {
        let path =
            std::env::temp_dir().join(format!("mors-bound-join-view-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.a (id INT, value INT)",
            "CREATE TABLE d.b (id INT, value INT)",
            "INSERT INTO d.a VALUES (1, 4), (2, 5)",
            "INSERT INTO d.b VALUES (1, 7)",
            "CREATE ROLE maker, reader",
            "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
            "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
            "GRANT CREATE VIEW ON DATABASE d TO maker",
            "GRANT SELECT ON TABLE d.a TO maker",
            "GRANT SELECT ON TABLE d.b TO maker",
        ] {
            sql(&mut admin, statement);
        }
        let mut maker = user(&engine, "m");
        let mut reader = user(&engine, "r");
        let select = "SELECT a.id AS id, sum(a.value + b.value) AS total FROM d.a a JOIN d.b b ON a.id = b.id GROUP BY a.id";
        sql(&mut maker, &format!("CREATE VIEW d.v AS {select}"));
        sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
        let expected = sql(&mut admin, select);
        assert_eq!(sql(&mut reader, "SELECT * FROM d.v").rows, expected.rows);
        assert!(!expected.rows.is_empty());
        sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM maker");
        denied(&mut reader, "SELECT * FROM d.v");
        sql(&mut admin, "GRANT SELECT ON TABLE d.b TO maker");
        drop((maker, reader, admin, engine));
        let engine = Engine::open(&path).unwrap();
        let mut admin = engine.session();
        let mut reader = user(&engine, "r");
        assert_eq!(sql(&mut reader, "SELECT * FROM d.v").rows, expected.rows);
        sql(&mut admin, "DROP TABLE d.b");
        assert!(reader.execute("SELECT * FROM d.v", &[], false).is_err());
        drop((reader, admin, engine));
        fs::remove_dir_all(path).unwrap();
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
        use crate::kv::{Database, TableDefinition};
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
            "orphan_grant",
        ] {
            let path = std::env::temp_dir()
                .join(format!("mors-view-corrupt-{}-{damage}", std::process::id()));
            let engine = Engine::open(&path).unwrap();
            let mut admin = engine.session();
            sql(&mut admin, "CREATE VIEW default.v AS SELECT 1 AS a");
            drop((admin, engine));
            let db = Database::builder()
                .open(path.join(crate::storage::DATABASE_FILE))
                .unwrap();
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
                    tx.open_table(FORMAT).unwrap().insert("version", 1).unwrap();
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
