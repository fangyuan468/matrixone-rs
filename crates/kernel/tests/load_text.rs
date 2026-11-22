mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn load(path: &std::path::Path, table: &str) -> String {
    format!(
        "LOAD DATA INFILE '{}' INTO TABLE {table} FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' PARALLEL 'true';",
        path.display()
    )
}

#[test]
fn mo_text_load_batches_atomically_and_preserves_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE items(id BIGINT NOT NULL, amount DECIMAL(15,2) NOT NULL, day DATE NOT NULL, name VARCHAR(20), PRIMARY KEY(id))",
    );
    let input = fixture.path.join("items.tbl");
    let mut text = String::new();
    for id in 1..=1_025 {
        text.push_str(&format!("{id}|12.34|1998-12-01|name-{id}|\n"));
    }
    std::fs::write(&input, text).unwrap();
    let reply = sql(&mut session, &load(&input, "items"));
    assert_eq!(reply.affected, 1_025);
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*),sum(id),min(day),max(day) FROM items"
        )
        .rows,
        vec![vec![
            Cell::Int(1_025),
            Cell::Int(525_825),
            Cell::Date("1998-12-01".into()),
            Cell::Date("1998-12-01".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,amount,day,name FROM items WHERE id=1025"
        )
        .rows,
        vec![vec![
            Cell::Int(1_025),
            Cell::Decimal("12.34".into()),
            Cell::Date("1998-12-01".into()),
            Cell::Text("name-1025".into()),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE rejected(id INT PRIMARY KEY, day DATE NOT NULL)",
    );
    let invalid = fixture.path.join("rejected.tbl");
    std::fs::write(&invalid, "1|1998-12-01|\n2|not-a-date|\n").unwrap();
    assert!(
        session
            .execute(&load(&invalid, "rejected"), &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM rejected").rows,
        vec![vec![Cell::Int(0)]]
    );
}
