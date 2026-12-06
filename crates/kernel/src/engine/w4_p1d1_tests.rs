use super::*;

#[test]
fn w4_p1d1_legacy_checks_once_and_auto_reuses_schema() {
    use crate::execute::route::{Mode, TEST_MODE};
    let path = std::env::temp_dir().join(format!("mors-w4-p1d1-reuse-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let sql = "WITH `dual` AS (SELECT 1 AS n), b AS (SELECT n FROM `dual`) SELECT n FROM b";
    TEST_MODE.set(Some(Mode::Legacy));
    W4_P1D1_CHECKS.set(0);
    W4_P1D1_REBINDS.set(0);
    let legacy = session.execute(sql, &[], false).unwrap();
    assert_eq!(legacy.rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(W4_P1D1_CHECKS.get(), 2);
    assert_eq!(W4_P1D1_REBINDS.get(), 0);
    W4_P1D1_CHECKED.with(|slot| assert!(slot.borrow().is_none()));
    TEST_MODE.set(Some(Mode::Auto));
    W4_P1D1_CHECKS.set(0);
    let auto = session.execute(sql, &[], false).unwrap();
    assert_eq!(auto.rows, legacy.rows);
    assert_eq!(W4_P1D1_CHECKS.get(), 2);
    assert_eq!(W4_P1D1_REBINDS.get(), 0);
    W4_P1D1_CHECKED.with(|slot| {
        let captured = slot.borrow();
        let (_, _, schemas) = captured.as_ref().expect("checked inputs");
        assert_eq!(schemas.len(), 2);
        assert_eq!(schemas[0].fields[0].name, "n");
        assert_eq!(schemas[1].fields[0].kind, schemas[0].fields[0].kind);
    });
    let direct = "WITH `dual` AS (SELECT 1 AS n) SELECT n FROM `dual`";
    assert_eq!(
        session.execute(direct, &[], false).unwrap().rows,
        legacy.rows
    );
    W4_P1D1_CHECKS.set(0);
    W4_P1D1_REBINDS.set(0);
    let result = session
        .execute(
            "WITH a AS (SELECT ? AS n) SELECT n FROM a",
            &[Cell::Text("hello".into())],
            false,
        )
        .unwrap();
    assert_eq!(result.rows, vec![vec![Cell::Text("hello".into())]]);
    assert_eq!(W4_P1D1_CHECKS.get(), 1);
    assert_eq!(W4_P1D1_REBINDS.get(), 1);
    W4_P1D1_CHECKED.with(|slot| {
        let captured = slot.borrow();
        let (_, inputs, schemas) = captured.as_ref().expect("parameterized input");
        assert!(inputs[0].contains("hello"));
        assert_eq!(schemas[0].fields[0].name, "n");
        assert!(matches!(
            schemas[0].fields[0].kind,
            crate::types::Kind::Text
        ));
    });
    TEST_MODE.set(None);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn w4_p1d1_live_select_retains_checked_input_and_shared_identity() {
    crate::execute::route::TEST_MODE.set(Some(crate::execute::route::Mode::Auto));
    let path = std::env::temp_dir().join(format!("mors-w4-p1d1-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE t(n INT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO t VALUES (1),(2)", &[], false)
        .unwrap();
    let sql = "WITH a AS (SELECT n FROM t WHERE n > ?) SELECT x.n FROM a x, a y WHERE x.n=y.n";
    // The existing parameter rule rejects duplicate expansion. Exercise
    // a bound declaration once and sharing separately.
    assert!(session.execute(sql, &[Cell::Int(1)], false).is_err());
    let sql = "WITH a AS (SELECT n FROM t WHERE n > ?) SELECT n FROM a";
    assert_eq!(
        session.execute(sql, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(2)]]
    );
    W4_P1D1_CHECKED.with(|slot| {
        let captured = slot.borrow();
        let (references, inputs, _) = captured.as_ref().expect("same-view binding");
        assert_eq!(references.len(), 1);
        assert!(inputs[0].contains('1'));
    });
    let sql = "WITH a AS (SELECT n FROM t) SELECT x.n FROM a x, a y WHERE x.n=y.n ORDER BY x.n";
    assert_eq!(
        session.execute(sql, &[], false).unwrap().rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    W4_P1D1_CHECKED.with(|slot| {
        let captured = slot.borrow();
        let (references, _, _) = captured.as_ref().expect("same-view binding");
        assert_eq!(references.len(), 2);
        assert_eq!(references[0], references[1]);
    });
    session.execute("SET @v=2", &[], false).unwrap();
    for mode in ["", "STRICT_TRANS_TABLES"] {
        session
            .execute(&format!("SET sql_mode='{mode}'"), &[], false)
            .unwrap();
        assert_eq!(
            session
                .execute("WITH a AS (SELECT @v AS n) SELECT n FROM a", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Text("2".into())]]
        );
        W4_P1D1_CHECKED.with(|slot| assert!(slot.borrow().is_none()));
    }
    session
        .execute(
            "PREPARE p FROM 'WITH a AS (SELECT ? AS n) SELECT n FROM a'",
            &[],
            false,
        )
        .unwrap();
    assert_eq!(
        session
            .execute("EXECUTE p USING @v", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)]]
    );
    session.execute("DEALLOCATE PREPARE p", &[], false).unwrap();
    crate::execute::route::TEST_MODE.set(None);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
