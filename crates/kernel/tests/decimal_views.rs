mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn decimal_views_bind_exact_types_and_reopen() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,d DECIMAL(20,2))");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,9007199254740993.25),(2,-2.50),(3,NULL)",
    );
    sql(
        &mut s,
        "CREATE VIEW v AS SELECT id,d+0.25 AS a,d*2.00 AS b,d/2 AS c FROM t",
    );
    sql(
        &mut s,
        "CREATE VIEW differences AS SELECT id,d-0.25 AS a,0.25-d AS b FROM t",
    );
    sql(&mut s, "CREATE VIEW nested AS SELECT id,a+0.50 AS a FROM v");
    sql(
        &mut s,
        "CREATE VIEW decimal_agg AS SELECT SUM(d+0.25) AS total FROM t",
    );
    sql(
        &mut s,
        "CREATE VIEW decimal_cte AS WITH input AS (SELECT id,d FROM t) SELECT id,d+0.25 AS a FROM input",
    );
    sql(&mut s, "CREATE TABLE limits(d DECIMAL(38,0))");
    sql(
        &mut s,
        "INSERT INTO limits VALUES(99999999999999999999999999999999999999)",
    );
    sql(
        &mut s,
        "CREATE VIEW overflow_v AS SELECT d+d AS n FROM limits",
    );
    assert!(s.execute("SELECT n FROM overflow_v", &[], false).is_err());
    assert!(
        s.execute(
            "CREATE VIEW invalid_bool AS SELECT d+TRUE AS n FROM t",
            &[],
            false
        )
        .is_err()
    );
    // The unrelated legacy guard must still reject scalar floating division.
    assert!(
        s.execute("CREATE VIEW float_v AS SELECT 1e0/2e0 AS n", &[], false)
            .is_err()
    );
    let check = |s: &mut mors_kernel::engine::Session| {
        let reply = sql(s, "SELECT a,b,c FROM v WHERE id=1");
        assert_eq!(
            reply.rows,
            vec![vec![
                Cell::Decimal("9007199254740993.50".into()),
                Cell::Decimal("18014398509481986.5000".into()),
                Cell::Decimal("4503599627370496.62500000".into())
            ]]
        );
        assert_eq!(
            reply
                .columns
                .iter()
                .map(|c| (c.kind.as_str(), c.scale))
                .collect::<Vec<_>>(),
            vec![
                ("decimal", Some(2)),
                ("decimal", Some(4)),
                ("decimal", Some(8))
            ]
        );
        assert_eq!(
            sql(s, "SELECT a FROM nested WHERE id=1").rows,
            vec![vec![Cell::Decimal("9007199254740994.00".into())]]
        );
        assert_eq!(
            sql(s, "SELECT a,b FROM differences WHERE id=1").rows,
            vec![vec![
                Cell::Decimal("9007199254740993.00".into()),
                Cell::Decimal("-9007199254740993.00".into())
            ]]
        );
        assert_eq!(
            sql(s, "SELECT a FROM v WHERE id=3").rows,
            vec![vec![Cell::Null]]
        );
        assert_eq!(
            sql(s, "SELECT a FROM v WHERE id=2").rows,
            vec![vec![Cell::Decimal("-2.25".into())]]
        );
        assert_eq!(
            sql(s, "SELECT total FROM decimal_agg").rows,
            vec![vec![Cell::Decimal("9007199254740991.25".into())]]
        );
        assert_eq!(
            sql(s, "SELECT a FROM decimal_cte WHERE id=1").rows,
            vec![vec![Cell::Decimal("9007199254740993.50".into())]]
        );
        assert!(s.execute("SELECT n FROM overflow_v", &[], false).is_err());
    };
    check(&mut s);
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    check(&mut s);
}
