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

fn run_injected(path: &Path, object: &str, stage: &str, mode: &str) {
    let log_path = path.join("membership-child.log");
    let log = fs::File::create(&log_path).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "engine::roles::lifecycle_tests::fault_child",
            "--nocapture",
        ])
        .env("MORS_TEST_ROLE_LIFECYCLE_PATH", path)
        .env("MORS_TEST_ROLE_OBJECT", object)
        .env(
            if mode == "fail" {
                "MORS_TEST_ROLE_FAIL"
            } else {
                "MORS_TEST_ROLE_CRASH"
            },
            stage,
        )
        .stdout(Stdio::from(log))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    if mode == "crash" {
        loop {
            if fs::read_to_string(&log_path)
                .unwrap()
                .contains(&format!("role-checkpoint:{stage}"))
            {
                break;
            }
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("checkpoint not reached: {object} {stage}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
    } else {
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("fault child timed out: {object} {stage}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            child.wait().unwrap().success(),
            "{}",
            fs::read_to_string(log_path).unwrap()
        );
    }
}

#[test]
fn membership_and_public_upgrade_are_atomic_across_failures_and_crashes() {
    for object in ["grant", "revoke", "create_public_user", "role", "user"] {
        let stages: &[&str] = match object {
            "grant" | "revoke" => &[
                "membership_record",
                "membership_before_commit",
                "membership_after_commit",
            ],
            "create_public_user" => &["user_before_commit", "user_after_commit"],
            _ => &[
                "drop_memberships",
                "drop_before_commit",
                "drop_after_commit",
            ],
        };
        for stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-membership-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                sql(&mut sys, "CREATE ROLE r,s");
                if object != "create_public_user" {
                    sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
                    if object != "grant" {
                        sql(&mut sys, "GRANT r,s TO u");
                    }
                }
                drop((sys, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                if object == "create_public_user" {
                    assert_eq!(
                        engine
                            .internal_account_user("sys", "u", None)
                            .unwrap()
                            .is_some(),
                        committed
                    );
                } else {
                    for role in ["r", "s"] {
                        let authorized = matches!(
                            engine.internal_account_user("sys", "u", Some(role)),
                            Ok(Some(_))
                        );
                        let expected = match object {
                            "grant" => committed,
                            "revoke" | "user" => !committed,
                            "role" => !committed || role == "s",
                            _ => unreachable!(),
                        };
                        assert_eq!(authorized, expected, "{object} {stage} {mode} {role}");
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "subprocess fixture for the parent fault-injection test"]
fn fault_child() {
    let path = std::env::var("MORS_TEST_ROLE_LIFECYCLE_PATH").expect("missing parent test fixture");
    let engine = Engine::open(Path::new(&path)).unwrap();
    let object = std::env::var("MORS_TEST_ROLE_OBJECT");
    if object.as_deref() == Ok("bootstrap_init") {
        assert!(engine.initialize_bootstrap("root", [7; 20]).is_err());
        return;
    }
    let mut system = if matches!(object.as_deref(), Ok("lock_admin" | "unlock_admin")) {
        engine.session_for_tenant(1).unwrap()
    } else if object.as_deref() == Ok("password_admin") {
        let tenant = engine
            .internal_account_admin("a", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        engine.session_for_tenant(tenant).unwrap()
    } else {
        engine.session()
    };
    let statement = match object.as_deref() {
        Ok("role") => "DROP ROLE r",
        Ok("roles") => "DROP ROLE r,s",
        Ok("create_roles") => "CREATE ROLE x,y",
        Ok("create_users") => {
            "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'"
        }
        Ok("create_extended_users") => {
            "CREATE USER u IDENTIFIED BY 'synthetic', `Ü$X` IDENTIFIED BY 'synthetic'"
        }
        Ok("users") => "DROP USER u,v",
        Ok("create_public_user") => "CREATE USER u IDENTIFIED BY 'synthetic'",
        Ok("create_host_user") => "CREATE USER u@'elsewhere' IDENTIFIED BY 'synthetic'",
        Ok("grant") => "GRANT r,s TO u",
        Ok("revoke") => "REVOKE r,s FROM u",
        Ok("grant_batch") => "GRANT r,s TO u,v,v",
        Ok("revoke_batch") => "REVOKE r,s FROM u,v,v",
        Ok("inheritance_grant") => "GRANT r TO s,u",
        Ok("inheritance_revoke") => "REVOKE r FROM s,u",
        Ok("inheritance_drop") => "DROP ROLE r",
        Ok("role_option_grant") => "GRANT r TO s,u WITH GRANT OPTION",
        Ok("role_option_revoke") => "REVOKE r FROM s,u",
        Ok("database_grant") => "GRANT CREATE TABLE ON DATABASE d TO r,s",
        Ok("database_revoke") => "REVOKE CREATE TABLE ON DATABASE d FROM r,s",
        Ok("view_ddl_grant") => "GRANT CREATE VIEW ON DATABASE d TO r,s WITH GRANT OPTION",
        Ok("view_ddl_revoke") => "REVOKE CREATE VIEW ON DATABASE d FROM r,s",
        Ok("alter_ddl_grant") => "GRANT ALTER TABLE ON DATABASE d TO r,s WITH GRANT OPTION",
        Ok("alter_ddl_revoke") => "REVOKE ALTER TABLE ON DATABASE d FROM r,s",
        Ok("account_all_grant") => "GRANT ALL ON ACCOUNT * TO r,s WITH GRANT OPTION",
        Ok("account_all_revoke") => "REVOKE ALL ON ACCOUNT * FROM r,s",
        Ok("database_all_grant") => "GRANT ALL ON DATABASE d TO r,s WITH GRANT OPTION",
        Ok("database_all_revoke") => "REVOKE ALL ON DATABASE d FROM r,s",
        Ok("ownership_database_grant") => "GRANT OWNERSHIP ON DATABASE d TO r,s WITH GRANT OPTION",
        Ok("ownership_database_revoke") => "REVOKE OWNERSHIP ON DATABASE d FROM r,s",
        Ok("ownership_table_grant") => "GRANT OWNERSHIP ON TABLE d.t TO r,s WITH GRANT OPTION",
        Ok("ownership_table_revoke") => "REVOKE OWNERSHIP ON TABLE d.t FROM r,s",
        Ok("ownership_view_grant") => "GRANT OWNERSHIP ON VIEW d.v TO r,s WITH GRANT OPTION",
        Ok("ownership_view_revoke") => "REVOKE OWNERSHIP ON VIEW d.v FROM r,s",
        Ok("table_all_grant") => "GRANT ALL ON TABLE d.t TO r,s WITH GRANT OPTION",
        Ok("table_all_revoke") => "REVOKE ALL ON TABLE d.t FROM r,s",
        Ok("create_table_option_grant") => {
            "GRANT CREATE TABLE ON DATABASE * TO r,s WITH GRANT OPTION"
        }
        Ok("create_table_option_revoke") => "REVOKE CREATE TABLE ON DATABASE * FROM r,s",
        Ok("drop_table_option_grant") => "GRANT DROP TABLE ON DATABASE * TO r,s WITH GRANT OPTION",
        Ok("drop_table_option_revoke") => "REVOKE DROP TABLE ON DATABASE * FROM r,s",
        Ok("drop_database_option_grant") => {
            "GRANT DROP DATABASE ON ACCOUNT * TO r,s WITH GRANT OPTION"
        }
        Ok("drop_database_option_revoke") => "REVOKE DROP DATABASE ON ACCOUNT * FROM r,s",
        Ok("create_database_grant") => "GRANT CREATE DATABASE ON ACCOUNT * TO r,s",
        Ok("create_database_revoke") => {
            "REVOKE IF EXISTS CREATE DATABASE ON ACCOUNT * FROM r,missing,s"
        }
        Ok("account_management_grant") => "GRANT CREATE USER ON ACCOUNT * TO r,s",
        Ok("account_management_revoke") => {
            "REVOKE IF EXISTS CREATE USER ON ACCOUNT * FROM r,missing,s"
        }
        Ok("mixed_account_grant") => "GRANT CONNECT,CREATE USER,DROP USER ON ACCOUNT * TO r,s",
        Ok("mixed_account_revoke") => {
            "REVOKE IF EXISTS CONNECT,CREATE USER,DROP USER ON ACCOUNT * FROM r,missing,s"
        }
        Ok("account_option_grant") => {
            "GRANT CREATE USER,DROP USER ON ACCOUNT * TO r,s WITH GRANT OPTION"
        }
        Ok("account_option_revoke") => {
            "REVOKE IF EXISTS CREATE USER,DROP USER ON ACCOUNT * FROM r,missing,s"
        }
        Ok("alter_role_grant") => "GRANT ALTER ROLE ON ACCOUNT * TO r,s",
        Ok("alter_role_revoke") => "REVOKE IF EXISTS ALTER ROLE ON ACCOUNT * FROM r,missing,s",
        Ok("manage_grants_grant") => "GRANT MANAGE GRANTS ON ACCOUNT * TO r,s WITH GRANT OPTION",
        Ok("manage_grants_revoke") => {
            "REVOKE IF EXISTS MANAGE GRANTS ON ACCOUNT * FROM r,missing,s"
        }
        Ok("rename_role") => "ALTER ROLE r RENAME TO renamed",
        Ok("role_rule_add") => "ALTER ROLE r ADD RULE \"SELECT a FROM d.t WHERE a>0\" ON TABLE d.t",
        Ok("role_rule_drop") => "ALTER ROLE r DROP RULE ON TABLE d.t",
        Ok("database_role_drop") => "DROP ROLE r,s",
        Ok("display_grant") => "GRANT CONNECT ON ACCOUNT * TO r,s",
        Ok("display_revoke") => "REVOKE CONNECT ON ACCOUNT * FROM r,s",
        Ok("table_grant") => "GRANT SELECT,INSERT ON TABLE d.t TO r,s",
        Ok("table_revoke") => "REVOKE SELECT,INSERT ON TABLE d.t FROM r,s",
        Ok("truncate_grant") => "GRANT SELECT,TRUNCATE ON TABLE d.t TO r,s",
        Ok("truncate_revoke") => "REVOKE SELECT,TRUNCATE ON TABLE d.t FROM r,s",
        Ok("option_grant") => "GRANT SELECT,TRUNCATE ON TABLE d.t TO r,s WITH GRANT OPTION",
        Ok("option_revoke") => "REVOKE SELECT,TRUNCATE ON TABLE d.t FROM r,s",
        Ok("view_select_option_grant") => "GRANT SELECT ON VIEW d.v TO r,s WITH GRANT OPTION",
        Ok("view_select_option_revoke") => "REVOKE SELECT ON VIEW d.v FROM r,s",
        Ok("catalog_grant") => "GRANT SELECT ON TABLE mo_catalog.mo_role TO r,s",
        Ok("catalog_revoke") => "REVOKE SELECT ON TABLE mo_catalog.mo_role FROM r,s",
        Ok("relation_catalog_grant") => "GRANT SELECT ON TABLE mo_catalog.mo_tables TO r,s",
        Ok("relation_catalog_revoke") => "REVOKE SELECT ON TABLE mo_catalog.mo_tables FROM r,s",
        Ok("database_catalog_grant") => "GRANT SELECT ON TABLE mo_catalog.mo_database TO r,s",
        Ok("database_catalog_revoke") => "REVOKE SELECT ON TABLE mo_catalog.mo_database FROM r,s",
        Ok("password_user") => "ALTER USER u IDENTIFIED BY 'synthetic-new'",
        Ok("password_admin") => "ALTER USER admin IDENTIFIED BY 'synthetic-new'",
        Ok("password_bootstrap") => "ALTER USER root IDENTIFIED BY 'synthetic-new'",
        Ok("lock_user") => "ALTER USER u LOCK",
        Ok("unlock_user") => "ALTER USER u UNLOCK",
        Ok("lock_admin") => "ALTER USER admin LOCK",
        Ok("unlock_admin") => "ALTER USER admin UNLOCK",
        Ok("lock_bootstrap") => "ALTER USER root LOCK",
        Ok("unlock_bootstrap") => "ALTER USER root UNLOCK",
        _ => "DROP USER u",
    };
    assert!(system.execute(statement, &[], false).is_err());
}

#[test]
fn role_rules_survive_failures_and_crashes_atomically() {
    for object in ["role_rule_add", "role_rule_drop"] {
        for stage in [
            "role_rule_record",
            "role_rule_before_commit",
            "role_rule_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-role-rule-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r",
                    "CREATE DATABASE d",
                    "CREATE TABLE d.t(a INT)",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "role_rule_drop" {
                    sql(
                        &mut admin,
                        "ALTER ROLE r ADD RULE \"SELECT a FROM d.t\" ON TABLE d.t",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "role_rule_add" {
                    usize::from(committed)
                } else {
                    usize::from(!committed)
                };
                assert_eq!(
                    admin
                        .execute("SHOW RULES ON ROLE r", &[], false)
                        .unwrap()
                        .rows
                        .len(),
                    expected,
                    "{object} {stage} {mode}"
                );
                drop((admin, engine));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn extended_ddl_grants_and_format_upgrade_are_atomic_across_failures_and_crashes() {
    for object in [
        "view_ddl_grant",
        "view_ddl_revoke",
        "alter_ddl_grant",
        "alter_ddl_revoke",
    ] {
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-view-ddl-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic',v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                    "CREATE DATABASE d",
                ] {
                    sql(&mut admin, statement);
                }
                let privilege = if object.starts_with("alter_") {
                    "ALTER TABLE"
                } else {
                    "CREATE VIEW"
                };
                if object.ends_with("revoke") {
                    sql(
                        &mut admin,
                        &format!("GRANT {privilege} ON DATABASE d TO r,s WITH GRANT OPTION"),
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for (name, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", name, Some(role))
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut session = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        session
                            .execute(
                                &format!("GRANT {privilege} ON DATABASE d TO recipient"),
                                &[],
                                false
                            )
                            .is_ok(),
                        expected,
                        "{object} {stage} {mode} {name}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn extended_user_upgrade_is_atomic_across_failures_and_crashes() {
    for stage in [
        "user_create_record",
        "user_before_commit",
        "user_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-user-extended-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut sys = engine.session();
            sql(&mut sys, "CREATE USER existing IDENTIFIED BY 'synthetic'");
            sql(&mut sys, "ALTER USER existing LOCK");
            drop((sys, engine));
            run_injected(&path, "create_extended_users", stage, mode);
            let engine = Engine::open(&path).unwrap();
            let committed = stage.ends_with("after_commit");
            for user in ["u", "ü$x"] {
                assert_eq!(
                    engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .is_some(),
                    committed,
                    "{stage} {mode} {user}"
                );
            }
            assert!(
                engine
                    .internal_account_user("sys", "existing", None)
                    .is_err()
            );
            let tx = engine.db.begin_read().unwrap();
            let format = tx.open_table(FORMAT).unwrap();
            assert_eq!(
                format.get("version").unwrap().unwrap().value(),
                crate::storage::STORAGE_FORMAT_VERSION
            );
            drop(format);
            drop(tx);
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn ownership_grants_survive_failures_and_crashes_atomically() {
    for object in [
        "ownership_database_grant",
        "ownership_database_revoke",
        "ownership_table_grant",
        "ownership_table_revoke",
        "ownership_view_grant",
        "ownership_view_revoke",
    ] {
        for stage in [
            "ownership_grant_record",
            "ownership_grant_before_commit",
            "ownership_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-ownership-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                    "CREATE DATABASE d",
                    "CREATE TABLE d.t (id INT)",
                    "CREATE VIEW d.v AS SELECT id FROM d.t",
                ] {
                    sql(&mut admin, statement);
                }
                if object.ends_with("revoke") {
                    sql(
                        &mut admin,
                        if object.contains("database") {
                            "GRANT OWNERSHIP ON DATABASE d TO r,s WITH GRANT OPTION"
                        } else if object.contains("view") {
                            "GRANT OWNERSHIP ON VIEW d.v TO r,s WITH GRANT OPTION"
                        } else {
                            "GRANT OWNERSHIP ON TABLE d.t TO r,s WITH GRANT OPTION"
                        },
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    let statement = if object.contains("database") {
                        format!("CREATE TABLE d.{role} (id INT)")
                    } else if object.contains("view") {
                        "SELECT * FROM d.v".to_owned()
                    } else {
                        "SELECT * FROM d.t".to_owned()
                    };
                    assert_eq!(
                        session.execute(&statement, &[], false).is_ok(),
                        expected,
                        "{object} {stage} {mode} {role}"
                    );
                    let delegation = if object.contains("database") {
                        "GRANT OWNERSHIP ON DATABASE d TO recipient"
                    } else if object.contains("view") {
                        "GRANT OWNERSHIP ON VIEW d.v TO recipient"
                    } else {
                        "GRANT OWNERSHIP ON TABLE d.t TO recipient"
                    };
                    assert_eq!(
                        session.execute(delegation, &[], false).is_ok(),
                        expected,
                        "delegation {object} {stage} {mode} {role}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn table_all_survives_failures_and_crashes_atomically() {
    for object in ["table_all_grant", "table_all_revoke"] {
        for stage in [
            "table_grant_record",
            "table_grant_before_commit",
            "table_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-table-all-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE DATABASE d",
                    "CREATE TABLE d.t (id INT)",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "table_all_revoke" {
                    sql(
                        &mut admin,
                        "GRANT ALL ON TABLE d.t TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage == "table_grant_after_commit";
                let expected = if object == "table_all_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for statement in ["SELECT * FROM d.t", "GRANT ALL ON TABLE d.t TO recipient"] {
                        assert_eq!(
                            actor.execute(statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn database_all_survives_failures_and_crashes_atomically() {
    for object in ["database_all_grant", "database_all_revoke"] {
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-database-all-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE DATABASE d",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "database_all_revoke" {
                    sql(
                        &mut admin,
                        "GRANT ALL ON DATABASE d TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage == "database_grant_after_commit";
                let expected = if object == "database_all_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for statement in [
                        format!("CREATE TABLE d.created_{user} (id INT)"),
                        "GRANT ALL ON DATABASE d TO recipient".to_owned(),
                    ] {
                        assert_eq!(
                            actor.execute(&statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn account_all_survives_failures_and_crashes_atomically() {
    for object in ["account_all_grant", "account_all_revoke"] {
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-all-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "account_all_revoke" {
                    sql(
                        &mut admin,
                        "GRANT ALL ON ACCOUNT * TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage == "database_grant_after_commit";
                let expected = if object == "account_all_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for statement in [
                        format!("CREATE ROLE created_{user}"),
                        "GRANT ALL ON ACCOUNT * TO recipient".to_owned(),
                    ] {
                        assert_eq!(
                            actor.execute(&statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn manage_grants_survives_failures_and_crashes_atomically() {
    for object in ["manage_grants_grant", "manage_grants_revoke"] {
        for stage in [
            "account_management_grant_record",
            "account_management_grant_before_commit",
            "account_management_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-manage-grants-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,target,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                    "CREATE USER victim IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "manage_grants_revoke" {
                    sql(
                        &mut admin,
                        "GRANT MANAGE GRANTS ON ACCOUNT * TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage == "account_management_grant_after_commit";
                let expected = if object == "manage_grants_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for statement in [
                        "GRANT target TO victim",
                        "GRANT MANAGE GRANTS ON ACCOUNT * TO recipient",
                    ] {
                        assert_eq!(
                            actor.execute(statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn alter_role_privilege_survives_failures_and_crashes_atomically() {
    for object in ["alter_role_grant", "alter_role_revoke"] {
        for stage in [
            "account_management_grant_record",
            "account_management_grant_before_commit",
            "account_management_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-alter-role-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,target_u,target_v",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "alter_role_revoke" {
                    sql(&mut admin, "GRANT ALTER ROLE ON ACCOUNT * TO r,s");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage == "account_management_grant_after_commit";
                let expected = if object == "alter_role_grant" {
                    committed
                } else {
                    !committed
                };
                for (user, target) in [("u", "target_u"), ("v", "target_v")] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    let statement = format!("ALTER ROLE {target} RENAME TO new_{target}");
                    assert_eq!(
                        actor.execute(&statement, &[], false).is_ok(),
                        expected,
                        "{object} {stage} {mode} {user}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn role_rename_survives_failures_and_crashes_atomically() {
    for stage in [
        "rename_users",
        "rename_edges",
        "rename_before_commit",
        "rename_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-role-rename-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut admin = engine.session();
            for statement in [
                "CREATE ROLE r,s",
                "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                "GRANT r TO s",
                "GRANT CREATE DATABASE ON ACCOUNT * TO r",
            ] {
                sql(&mut admin, statement);
            }
            drop((admin, engine));
            run_injected(&path, "rename_role", stage, mode);
            let engine = Engine::open(&path).unwrap();
            let expected = if stage == "rename_after_commit" {
                "renamed"
            } else {
                "r"
            };
            let u = engine
                .internal_account_user("sys", "u", None)
                .unwrap()
                .unwrap()
                .session;
            assert_eq!(u.role, expected, "{stage} {mode}");
            let v = engine
                .internal_account_user("sys", "v", None)
                .unwrap()
                .unwrap()
                .session;
            sql(
                &mut engine.session_for_user(u).unwrap(),
                "CREATE DATABASE user_db",
            );
            sql(
                &mut engine.session_for_user(v).unwrap(),
                "CREATE DATABASE inherited_db",
            );
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn role_options_and_memberships_survive_failures_and_crashes_atomically() {
    for object in ["role_option_grant", "role_option_revoke"] {
        for stage in [
            "inheritance_record",
            "membership_record",
            "inheritance_before_commit",
            "membership_before_commit",
            "inheritance_after_commit",
            "membership_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-role-option-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,t,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE t",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "role_option_revoke" {
                    sql(&mut admin, "GRANT r TO s,u WITH GRANT OPTION");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "role_option_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    if user == "u" {
                        sql(&mut actor, "SET SECONDARY ROLE ALL");
                    }
                    assert_eq!(
                        actor.execute("GRANT r TO recipient", &[], false).is_ok(),
                        expected,
                        "{object} {stage} {mode} {user}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn drop_options_survive_failures_and_crashes_atomically() {
    for object in [
        "drop_table_option_grant",
        "drop_table_option_revoke",
        "drop_database_option_grant",
        "drop_database_option_revoke",
    ] {
        let privilege = if object.contains("drop_table") {
            "DROP TABLE ON DATABASE *"
        } else {
            "DROP DATABASE ON ACCOUNT *"
        };
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-drop-option-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object.ends_with("revoke") {
                    sql(
                        &mut admin,
                        &format!("GRANT {privilege} TO r,s WITH GRANT OPTION"),
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        actor
                            .execute(&format!("GRANT {privilege} TO recipient"), &[], false)
                            .is_ok(),
                        expected,
                        "{object} {stage} {mode} {user}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn create_table_options_survive_failures_and_crashes_atomically() {
    for object in ["create_table_option_grant", "create_table_option_revoke"] {
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-create-table-option-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "create_table_option_revoke" {
                    sql(
                        &mut admin,
                        "GRANT CREATE TABLE ON DATABASE * TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "create_table_option_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        actor
                            .execute("GRANT CREATE TABLE ON DATABASE * TO recipient", &[], false)
                            .is_ok(),
                        expected,
                        "{object} {stage} {mode} {user}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn account_management_grants_survive_failures_and_crashes_atomically() {
    for object in ["account_management_grant", "account_management_revoke"] {
        for stage in [
            "account_management_grant_record",
            "account_management_grant_before_commit",
            "account_management_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-management-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "account_management_revoke" {
                    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO r,s");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "account_management_grant" {
                    committed
                } else {
                    !committed
                };
                for (user, created) in [("u", "created_u"), ("v", "created_v")] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    let statement = format!("CREATE USER {created} IDENTIFIED BY 'synthetic'");
                    assert_eq!(
                        actor.execute(&statement, &[], false).is_ok(),
                        expected,
                        "{object} {stage} {mode} {user}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn account_management_options_survive_failures_and_crashes_atomically() {
    for object in ["account_option_grant", "account_option_revoke"] {
        for stage in [
            "mixed_account_grant_record",
            "mixed_account_grant_before_commit",
            "mixed_account_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-account-option-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,recipient_u,recipient_v",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "account_option_revoke" {
                    sql(
                        &mut admin,
                        "GRANT CREATE USER,DROP USER ON ACCOUNT * TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "account_option_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for privilege in ["CREATE USER", "DROP USER"] {
                        let statement =
                            format!("GRANT {privilege} ON ACCOUNT * TO recipient_{user}");
                        assert_eq!(
                            actor.execute(&statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn mixed_account_grants_survive_failures_and_crashes_atomically() {
    for object in ["mixed_account_grant", "mixed_account_revoke"] {
        for stage in [
            "mixed_account_grant_record",
            "mixed_account_grant_before_commit",
            "mixed_account_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-mixed-account-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                    "CREATE USER subject_u IDENTIFIED BY 'synthetic'",
                    "CREATE USER subject_v IDENTIFIED BY 'synthetic'",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "mixed_account_revoke" {
                    sql(
                        &mut admin,
                        "GRANT CONNECT,CREATE USER,DROP USER ON ACCOUNT * TO r,s",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "mixed_account_grant" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    let identity = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut actor = engine.session_for_user(identity).unwrap();
                    for statement in [
                        format!("CREATE USER fresh_{user} IDENTIFIED BY 'synthetic'"),
                        format!("DROP USER subject_{user}"),
                    ] {
                        assert_eq!(
                            actor.execute(&statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {user} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn create_database_grants_survive_failures_and_crashes_atomically() {
    for object in ["create_database_grant", "create_database_revoke"] {
        for stage in [
            "create_database_grant_record",
            "create_database_grant_before_commit",
            "create_database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-create-database-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "create_database_revoke" {
                    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r,s");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "create_database_grant" {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    assert_eq!(
                        session
                            .execute(&format!("CREATE DATABASE {role}"), &[], false)
                            .is_ok(),
                        expected,
                        "{object} {stage} {mode} {role}"
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn table_grants_survive_failures_and_crashes_atomically() {
    for object in [
        "table_grant",
        "table_revoke",
        "truncate_grant",
        "truncate_revoke",
        "option_grant",
        "option_revoke",
    ] {
        for stage in [
            "table_grant_record",
            "table_grant_before_commit",
            "table_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-table-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,target",
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                    "CREATE DATABASE d",
                    "CREATE TABLE d.t (a INT)",
                ] {
                    sql(&mut admin, statement);
                }
                if object.ends_with("revoke") {
                    let grant = if object.starts_with("option_") {
                        "GRANT SELECT,TRUNCATE ON TABLE d.t TO r,s WITH GRANT OPTION"
                    } else if object.starts_with("truncate_") {
                        "GRANT SELECT,TRUNCATE ON TABLE d.t TO r,s"
                    } else {
                        "GRANT SELECT,INSERT ON TABLE d.t TO r,s"
                    };
                    sql(&mut admin, grant);
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    let statements =
                        if object.starts_with("truncate_") || object.starts_with("option_") {
                            ["SELECT * FROM d.t", "TRUNCATE TABLE d.t"]
                        } else {
                            ["SELECT * FROM d.t", "INSERT INTO d.t VALUES (1)"]
                        };
                    for statement in statements {
                        assert_eq!(
                            session.execute(statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {role} {statement}"
                        );
                    }
                    if object.starts_with("option_") {
                        assert_eq!(
                            session
                                .execute("GRANT SELECT,TRUNCATE ON TABLE d.t TO target", &[], false)
                                .is_ok(),
                            expected,
                            "{object} {stage} {mode} {role} delegation"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn view_grant_options_survive_failures_and_crashes_atomically() {
    for object in ["view_select_option_grant", "view_select_option_revoke"] {
        for stage in [
            "view_grant_record",
            "view_grant_before_commit",
            "view_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-view-option-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s,target",
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                    "CREATE DATABASE d",
                    "CREATE TABLE d.t (a INT)",
                    "CREATE VIEW d.v AS SELECT a FROM d.t",
                ] {
                    sql(&mut admin, statement);
                }
                if object.ends_with("revoke") {
                    sql(
                        &mut admin,
                        "GRANT SELECT ON VIEW d.v TO r,s WITH GRANT OPTION",
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    for statement in ["SELECT a FROM d.v", "GRANT SELECT ON VIEW d.v TO target"] {
                        assert_eq!(
                            session.execute(statement, &[], false).is_ok(),
                            expected,
                            "{object} {stage} {mode} {role} {statement}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn system_catalog_grants_and_reader_gate_commit_atomically() {
    for object in [
        "catalog_grant",
        "catalog_revoke",
        "relation_catalog_grant",
        "relation_catalog_revoke",
        "database_catalog_grant",
        "database_catalog_revoke",
    ] {
        for stage in [
            "table_grant_record",
            "table_grant_before_commit",
            "table_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-catalog-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                ] {
                    sql(&mut admin, statement);
                }
                let (target, column) = if object.starts_with("relation_") {
                    ("mo_tables", "relname")
                } else if object.starts_with("database_") {
                    ("mo_database", "datname")
                } else {
                    ("mo_role", "role_name")
                };
                if object.ends_with("revoke") {
                    sql(
                        &mut admin,
                        &format!("GRANT SELECT ON TABLE mo_catalog.{target} TO r,s"),
                    );
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object.ends_with("grant") {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    assert_eq!(
                        session
                            .execute(
                                &format!("SELECT {column} FROM mo_catalog.{target}"),
                                &[],
                                false
                            )
                            .is_ok(),
                        expected,
                        "{object} {stage} {mode} {role}"
                    );
                }
                let tx = engine.db.begin_read().unwrap();
                let format = tx.open_table(FORMAT).unwrap();
                let version = format.get("version").unwrap().unwrap().value();
                assert_eq!(
                    version,
                    crate::storage::STORAGE_FORMAT_VERSION,
                    "{object} {stage} {mode}"
                );
                drop(format);
                drop(tx);
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn display_grants_survive_failures_and_crashes_atomically() {
    for object in ["display_grant", "display_revoke"] {
        for stage in [
            "database_grant_record",
            "database_grant_before_commit",
            "database_grant_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-display-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                for statement in [
                    "CREATE ROLE r,s",
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    "GRANT r TO u",
                    "GRANT s TO v",
                    "CREATE DATABASE d",
                    "GRANT CREATE TABLE ON DATABASE d TO r,s",
                ] {
                    sql(&mut admin, statement);
                }
                if object == "display_revoke" {
                    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO r,s");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "display_grant" {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let identity = engine
                        .internal_account_user("sys", user, Some(role))
                        .unwrap()
                        .unwrap();
                    let mut session = engine.session_for_user(identity.session).unwrap();
                    assert_eq!(
                        session.execute("USE d", &[], false).is_ok(),
                        expected,
                        "{object} {stage} {mode} {role}"
                    );
                    sql(&mut session, &format!("CREATE TABLE d.{role} (a INT)"));
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn database_grants_and_role_deletion_are_atomic_across_failures_and_crashes() {
    for object in ["database_grant", "database_revoke", "database_role_drop"] {
        let stages: &[&str] = if object == "database_role_drop" {
            &[
                "drop_database_grants",
                "drop_before_commit",
                "drop_after_commit",
            ]
        } else {
            &[
                "database_grant_record",
                "database_grant_before_commit",
                "database_grant_after_commit",
            ]
        };
        for stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-db-grant-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut admin = engine.session();
                sql(&mut admin, "CREATE ROLE r,s");
                sql(
                    &mut admin,
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                );
                sql(&mut admin, "GRANT r TO u");
                sql(&mut admin, "GRANT s TO v");
                sql(&mut admin, "CREATE DATABASE d");
                if object != "database_grant" {
                    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r,s");
                }
                if object == "database_role_drop" {
                    sql(&mut admin, "CREATE TABLE d.t (a INT)");
                    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO r,s");
                }
                drop((admin, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "database_grant" {
                    committed
                } else {
                    !committed
                };
                for (user, role) in [("u", "r"), ("v", "s")] {
                    let can_create = match engine.internal_account_user("sys", user, Some(role)) {
                        Ok(Some(identity)) => {
                            let mut session = engine.session_for_user(identity.session).unwrap();
                            if object == "database_role_drop" {
                                assert_eq!(
                                    session.execute("SELECT * FROM d.t", &[], false).is_ok(),
                                    expected
                                );
                            }
                            session
                                .execute(&format!("CREATE TABLE d.{role} (a INT)"), &[], false)
                                .is_ok()
                        }
                        _ => false,
                    };
                    assert_eq!(can_create, expected, "{object} {stage} {mode} {role}");
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn inheritance_and_mixed_memberships_survive_failures_and_crashes_atomically() {
    for object in [
        "inheritance_grant",
        "inheritance_revoke",
        "inheritance_drop",
    ] {
        let stages: &[&str] = if object == "inheritance_drop" {
            &[
                "drop_inheritance",
                "drop_before_commit",
                "drop_after_commit",
            ]
        } else {
            &[
                "inheritance_record",
                "inheritance_before_commit",
                "inheritance_after_commit",
            ]
        };
        for stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-inheritance-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                sql(&mut sys, "CREATE ROLE r,s");
                sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
                sql(&mut sys, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
                sql(&mut sys, "GRANT s TO u");
                if object != "inheritance_grant" {
                    sql(&mut sys, "GRANT r TO s,u");
                }
                drop((sys, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "inheritance_grant" {
                    committed
                } else {
                    !committed
                };
                let direct = matches!(
                    engine.internal_account_user("sys", "u", Some("r")),
                    Ok(Some(_))
                );
                let identity = engine
                    .internal_account_user("sys", "u", Some("s"))
                    .unwrap()
                    .unwrap()
                    .session;
                let mut member = engine.session_for_user(identity).unwrap();
                let inherited = member.execute("CREATE DATABASE proof", &[], false).is_ok();
                assert_eq!(
                    (direct, inherited),
                    (expected, expected),
                    "{object} {stage} {mode}"
                );
                drop((member, engine));
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn batch_memberships_survive_failure_and_crash_atomically() {
    for object in ["grant_batch", "revoke_batch"] {
        for stage in [
            "membership_record",
            "membership_before_commit",
            "membership_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-membership-batch-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                sql(&mut sys, "CREATE ROLE r,s");
                sql(
                    &mut sys,
                    "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                );
                if object == "revoke_batch" {
                    sql(&mut sys, "GRANT r,s TO u,v");
                }
                drop((sys, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                let expected = if object == "grant_batch" {
                    committed
                } else {
                    !committed
                };
                for user in ["u", "v"] {
                    for role in ["r", "s"] {
                        let authorized = matches!(
                            engine.internal_account_user("sys", user, Some(role)),
                            Ok(Some(_))
                        );
                        assert_eq!(
                            authorized, expected,
                            "{object} {stage} {mode} {user} {role}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn user_locks_survive_failure_and_crash_atomically() {
    for object in [
        "lock_user",
        "unlock_user",
        "lock_admin",
        "unlock_admin",
        "lock_bootstrap",
        "unlock_bootstrap",
    ] {
        for stage in [
            "user_lock_record",
            "user_lock_before_commit",
            "user_lock_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-user-lock-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut system = if object.ends_with("admin") {
                    engine
                        .create_internal_account("a", "admin", [7; 20])
                        .unwrap();
                    engine.session_for_tenant(1).unwrap()
                } else if object.ends_with("bootstrap") {
                    engine.initialize_bootstrap("root", [7; 20]).unwrap();
                    engine.session()
                } else {
                    let mut system = engine.session();
                    sql(&mut system, "CREATE USER u IDENTIFIED BY 'synthetic'");
                    system
                };
                if object.starts_with("unlock") {
                    let name = if object.ends_with("admin") {
                        "admin"
                    } else if object.ends_with("bootstrap") {
                        "root"
                    } else {
                        "u"
                    };
                    sql(&mut system, &format!("ALTER USER {name} LOCK"));
                }
                drop((system, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let available = if object.ends_with("admin") {
                    matches!(engine.internal_account_admin("a", "admin"), Ok(Some(_)))
                } else if object.ends_with("bootstrap") {
                    engine.bootstrap_verifier().is_ok()
                } else {
                    matches!(engine.internal_account_user("sys", "u", None), Ok(Some(_)))
                };
                let committed = stage.ends_with("after_commit");
                let expected_available = if object.starts_with("lock") {
                    !committed
                } else {
                    committed
                };
                assert_eq!(available, expected_available, "{object} {stage} {mode}");
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn password_changes_survive_failure_and_crash_atomically() {
    use sha1::{Digest, Sha1};
    let digest = |password: &[u8]| -> [u8; 20] { Sha1::digest(Sha1::digest(password)).into() };
    for object in ["password_admin", "password_user", "password_bootstrap"] {
        for stage in [
            "password_record",
            "password_before_commit",
            "password_after_commit",
        ] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-password-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                if object == "password_admin" {
                    engine
                        .create_internal_account("a", "admin", digest(b"synthetic-old"))
                        .unwrap();
                } else if object == "password_user" {
                    sql(
                        &mut engine.session(),
                        "CREATE USER u IDENTIFIED BY 'synthetic-old'",
                    );
                } else {
                    engine
                        .initialize_bootstrap("root", digest(b"synthetic-old"))
                        .unwrap();
                }
                drop(engine);
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let actual = if object == "password_admin" {
                    engine
                        .internal_account_admin("a", "admin")
                        .unwrap()
                        .unwrap()
                        .verifier
                } else if object == "password_user" {
                    engine
                        .internal_account_user("sys", "u", None)
                        .unwrap()
                        .unwrap()
                        .verifier
                } else {
                    engine.bootstrap_verifier().unwrap()
                };
                let expected = if stage.ends_with("after_commit") {
                    digest(b"synthetic-new")
                } else {
                    digest(b"synthetic-old")
                };
                assert!(actual == expected, "{object} {stage} {mode}");
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn password_history_and_verifier_survive_failures_and_crashes_atomically() {
    use sha1::{Digest, Sha1};
    let digest = |password: &[u8]| -> [u8; 20] { Sha1::digest(Sha1::digest(password)).into() };
    for stage in [
        "password_record",
        "password_before_commit",
        "password_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-password-history-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(&mut session, "SET GLOBAL password_history=3");
            sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic-old'");
            drop((session, engine));
            run_injected(&path, "password_user", stage, mode);
            let engine = Engine::open(&path).unwrap();
            let committed = stage == "password_after_commit";
            let actual = engine
                .internal_account_user("sys", "u", None)
                .unwrap()
                .unwrap()
                .verifier;
            assert_eq!(
                actual,
                digest(if committed {
                    b"synthetic-new"
                } else {
                    b"synthetic-old"
                })
            );
            let mut session = engine.session();
            assert_eq!(
                session
                    .execute("ALTER USER u IDENTIFIED BY 'synthetic-old'", &[], false)
                    .unwrap_err()
                    .code,
                20301
            );
            assert_eq!(
                session
                    .execute("ALTER USER u IDENTIFIED BY 'synthetic-new'", &[], false)
                    .is_err(),
                committed
            );
            drop((session, engine));
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn user_host_upgrade_is_atomic_across_failures_and_crashes() {
    for stage in [
        "user_create_record",
        "user_before_commit",
        "user_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-user-host-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            sql(&mut engine.session(), "CREATE ROLE keep_role");
            drop(engine);
            run_injected(&path, "create_host_user", stage, mode);
            let engine = Engine::open(&path).unwrap();
            let rows = engine
                .session()
                .execute(
                    "SELECT user_host FROM mo_catalog.mo_user WHERE user_name='u'",
                    &[],
                    false,
                )
                .unwrap()
                .rows;
            if stage == "user_after_commit" {
                assert_eq!(rows, vec![vec![Cell::Text("elsewhere".into())]]);
            } else {
                assert!(rows.is_empty());
            }
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn bootstrap_initialization_survives_failure_and_crash_atomically() {
    for stage in [
        "bootstrap_record",
        "bootstrap_before_commit",
        "bootstrap_after_commit",
    ] {
        for mode in ["fail", "crash"] {
            let path = std::env::temp_dir().join(format!(
                "mors-bootstrap-{}-{stage}-{mode}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            sql(&mut session, "CREATE TABLE keep_me (id INT)");
            sql(&mut session, "INSERT INTO keep_me VALUES (42)");
            drop((session, engine));
            run_injected(&path, "bootstrap_init", stage, mode);
            let engine = Engine::open(&path).unwrap();
            engine.initialize_bootstrap("root", [8; 20]).unwrap();
            assert_eq!(
                engine.bootstrap_verifier().unwrap(),
                if stage.ends_with("after_commit") {
                    [7; 20]
                } else {
                    [8; 20]
                }
            );
            let result = engine
                .session()
                .execute("SELECT id FROM keep_me", &[], false)
                .unwrap();
            assert_eq!(result.rows, vec![vec![Cell::Int(42)]]);
            drop(engine);
            fs::remove_dir_all(path).unwrap();
        }
    }
}

#[test]
fn user_batches_survive_failure_and_crash_atomically() {
    for object in ["create_users", "users"] {
        let stages: &[&str] = if object == "create_users" {
            &[
                "user_create_record",
                "user_before_commit",
                "user_after_commit",
            ]
        } else {
            &["drop_record", "drop_before_commit", "drop_after_commit"]
        };
        for stage in stages {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-user-batch-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                if object == "users" {
                    sql(&mut sys, "CREATE ROLE r");
                    sql(
                        &mut sys,
                        "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
                    );
                    sql(&mut sys, "GRANT r TO u");
                    sql(&mut sys, "GRANT r TO v");
                }
                drop((sys, engine));
                run_injected(&path, object, stage, mode);
                let engine = Engine::open(&path).unwrap();
                let committed = stage.ends_with("after_commit");
                for user in ["u", "v"] {
                    let exists = engine
                        .internal_account_user("sys", user, None)
                        .unwrap()
                        .is_some();
                    assert_eq!(
                        exists,
                        if object == "users" {
                            !committed
                        } else {
                            committed
                        },
                        "{object} {stage} {mode} {user}"
                    );
                    if object == "users" {
                        assert_eq!(
                            engine
                                .internal_account_user("sys", user, Some("r"))
                                .unwrap()
                                .is_some(),
                            !committed,
                            "membership {stage} {mode} {user}"
                        );
                    }
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn batch_creation_failure_never_persists_only_one_role() {
    let exe = std::env::current_exe().unwrap();
    for stage in [
        "role_create_record",
        "role_before_commit",
        "role_after_commit",
    ] {
        let path = std::env::temp_dir().join(format!(
            "mors-role-batch-failure-{}-{stage}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        drop(Engine::open(&path).unwrap());
        let output = Command::new(&exe)
            .args([
                "--ignored",
                "--exact",
                "engine::roles::lifecycle_tests::fault_child",
                "--nocapture",
            ])
            .env("MORS_TEST_ROLE_LIFECYCLE_PATH", &path)
            .env("MORS_TEST_ROLE_OBJECT", "create_roles")
            .env("MORS_TEST_ROLE_FAIL", stage)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let engine = Engine::open(&path).unwrap();
        for (user, role) in [("u", "x"), ("v", "y")] {
            let result = engine.create_user(0, user, role, [7; 20]);
            assert_eq!(
                result.is_ok(),
                stage == "role_after_commit",
                "{stage} {role}"
            );
        }
        drop(engine);
        fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn deletion_and_permissions_survive_failure_and_crash_atomically() {
    let exe = std::env::current_exe().unwrap();
    for object in ["role", "user", "roles"] {
        for stage in ["drop_record", "drop_before_commit", "drop_after_commit"] {
            for mode in ["fail", "crash"] {
                let path = std::env::temp_dir().join(format!(
                    "mors-role-lifecycle-{}-{object}-{stage}-{mode}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let mut sys = engine.session();
                for statement in [
                    "CREATE ROLE r",
                    "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    "GRANT CREATE DATABASE ON ACCOUNT * TO r",
                ] {
                    sql(&mut sys, statement);
                }
                let identity = engine
                    .internal_account_user("sys", "u", None)
                    .unwrap()
                    .unwrap()
                    .session;
                let mut user = engine.session_for_user(identity.clone()).unwrap();
                sql(&mut user, "CREATE DATABASE mine");
                sql(&mut user, "CREATE TABLE mine.t(id INT)");
                let other = if object == "roles" {
                    sql(&mut sys, "CREATE ROLE s");
                    sql(
                        &mut sys,
                        "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
                    );
                    sql(&mut sys, "GRANT CREATE DATABASE ON ACCOUNT * TO s");
                    let identity = engine
                        .internal_account_user("sys", "v", None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut user = engine.session_for_user(identity.clone()).unwrap();
                    sql(&mut user, "CREATE DATABASE yours");
                    sql(&mut user, "CREATE TABLE yours.t(id INT)");
                    Some(identity)
                } else {
                    None
                };
                drop((sys, user, engine));
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::roles::lifecycle_tests::fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_ROLE_LIFECYCLE_PATH", &path)
                    .env("MORS_TEST_ROLE_OBJECT", object)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_ROLE_FAIL"
                        } else {
                            "MORS_TEST_ROLE_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                if mode == "crash" {
                    loop {
                        if fs::read_to_string(&log_path)
                            .unwrap()
                            .contains(&format!("role-checkpoint:{stage}"))
                        {
                            break;
                        }
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("checkpoint not reached: {object} {stage}");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    child.kill().unwrap();
                    child.wait().unwrap();
                } else {
                    while child.try_wait().unwrap().is_none() {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            panic!("fault child timed out");
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(child.wait().unwrap().success());
                }
                let engine = Engine::open(&path).unwrap();
                let valid = engine.session_for_user(identity).is_ok();
                assert_eq!(
                    valid,
                    stage != "drop_after_commit",
                    "{object} {stage} {mode}"
                );
                if let Some(other) = other {
                    assert_eq!(
                        engine.session_for_user(other).is_ok(),
                        stage != "drop_after_commit",
                        "second role: {stage} {mode}"
                    );
                }
                if object == "role" && stage == "drop_after_commit" {
                    let mut sys = engine.session();
                    sql(&mut sys, "CREATE ROLE r");
                    assert!(engine.internal_account_user("sys", "u", Some("r")).is_err());
                    sql(&mut sys, "DROP USER u");
                    sql(
                        &mut sys,
                        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
                    );
                    let identity = engine
                        .internal_account_user("sys", "u", None)
                        .unwrap()
                        .unwrap()
                        .session;
                    let mut user = engine.session_for_user(identity).unwrap();
                    assert_eq!(
                        user.execute("SELECT id FROM mine.t", &[], false)
                            .unwrap_err()
                            .code,
                        20101
                    );
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

#[test]
fn rewrite_grant_times_follow_memberships_and_real_option_changes() {
    let path = std::env::temp_dir().join(format!("mors-grant-times-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE ROLE r,s,t");
    sql(
        &mut session,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE t",
    );
    sql(&mut session, "GRANT r TO s,u");
    let times = |engine: &Engine| {
        let tx = engine.db.begin_read().unwrap();
        tx.open_table(grant_options::GRANT_TIMES)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_owned(), value.value())
            })
            .collect::<Vec<_>>()
    };
    let initial = times(&engine);
    assert_eq!(initial.len(), 2);
    // Distinguish a no-op from a re-grant without crossing a wall-clock second.
    {
        let tx = engine.db.begin_write().unwrap();
        for (key, _) in &initial {
            tx.open_table(grant_options::GRANT_TIMES)
                .unwrap()
                .insert(key.as_str(), 1)
                .unwrap();
        }
        tx.commit().unwrap();
    }
    sql(&mut session, "GRANT r TO s,u");
    let unchanged = times(&engine);
    assert_eq!(unchanged.len(), 2);
    assert!(unchanged.iter().all(|(_, time)| *time == 1));
    sql(&mut session, "GRANT r TO s,u WITH GRANT OPTION");
    let changed = times(&engine);
    assert_eq!(changed.len(), 2);
    assert!(changed.iter().all(|(_, time)| *time > 1));
    drop((session, engine));
    let engine = Engine::open(&path).unwrap();
    assert_eq!(times(&engine), changed);
    let mut session = engine.session();
    sql(&mut session, "REVOKE r FROM u");
    assert_eq!(times(&engine).len(), 1);
    sql(&mut session, "DROP ROLE s");
    assert!(times(&engine).is_empty());
    drop((session, engine));
    drop(Engine::open(&path).unwrap());
    fs::remove_dir_all(path).unwrap();
}
