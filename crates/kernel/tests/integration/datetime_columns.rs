use crate::common::{Fixture, sql};

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    crate::common::physical::format_version(&fixture.path)
}

#[test]
fn datetime_noop_or_failed_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(d DATETIME(6))",
    );
    assert!(
        session
            .execute("ALTER TABLE existing ADD COLUMN id DATETIME(3)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("CREATE TABLE invalid(d DATETIME(7))", &[], false)
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 91);
}
