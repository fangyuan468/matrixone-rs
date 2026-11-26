mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn delete_limit_obeys_referential_actions_and_rollback() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE p(id INT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TABLE c(id INT PRIMARY KEY,pid INT,KEY ip(pid),\
        FOREIGN KEY(pid) REFERENCES p(id) ON DELETE CASCADE)",
    );
    sql(
        &mut s,
        "CREATE TABLE r(id INT PRIMARY KEY,pid INT,\
        FOREIGN KEY(pid) REFERENCES p(id) ON DELETE RESTRICT)",
    );
    sql(&mut s, "INSERT INTO p VALUES(1),(2)");
    sql(&mut s, "INSERT INTO c VALUES(1,1),(2,2)");
    sql(&mut s, "INSERT INTO r VALUES(2,2)");
    assert_eq!(
        s.execute("DELETE FROM p WHERE id=2 LIMIT 1", &[], false)
            .unwrap_err()
            .code,
        1451
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM p").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "DELETE FROM p WHERE id=1 LIMIT 1");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM c WHERE pid=1").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM c WHERE pid=1").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "DELETE FROM p WHERE id=1 LIMIT 1");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM c WHERE pid=1").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn ddl_binds_type_families_key_subsets_and_dynamic_catalogs() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(a INT,b VARCHAR(20),c INT,d INT,PRIMARY KEY(a,b),UNIQUE KEY uk_c(c))",
    );
    sql(
        &mut s,
        "CREATE TABLE child(id INT PRIMARY KEY,a INT,b VARCHAR(64),c INT,\
         CONSTRAINT fk_pair FOREIGN KEY(a,b) REFERENCES parent(a,b) ON UPDATE CASCADE ON DELETE CASCADE,\
         CONSTRAINT fk_c FOREIGN KEY(c) REFERENCES parent(c) ON UPDATE SET NULL ON DELETE SET NULL)",
    );
    for statement in [
        "CREATE TABLE bad_type(x BIGINT,FOREIGN KEY(x) REFERENCES parent(a))",
        "CREATE TABLE bad_key(x INT,FOREIGN KEY(x) REFERENCES parent(d))",
        "CREATE TABLE bad_width(x VARCHAR(65),FOREIGN KEY(x) REFERENCES parent(b))",
    ] {
        // INT and BIGINT are distinct MO type families; VARCHAR widths may differ.
        if statement == bad_width() {
            sql(&mut s, statement);
        } else {
            assert!(s.execute(statement, &[], false).is_err(), "{statement}");
        }
    }

    sql(&mut s, "INSERT INTO parent VALUES(1,'one',10,0)");
    sql(&mut s, "INSERT INTO child VALUES(1,1,'one',10)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT constraint_name,update_rule,delete_rule,unique_constraint_name \
             FROM information_schema.referential_constraints \
             WHERE constraint_schema='default' AND table_name='child' ORDER BY constraint_name",
        )
        .rows,
        vec![
            vec![
                text("fk_c"),
                text("SET_NULL"),
                text("SET_NULL"),
                text("UNIQUE")
            ],
            vec![
                text("fk_pair"),
                text("CASCADE"),
                text("CASCADE"),
                text("PRIMARY")
            ],
        ],
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT constraint_name,column_name,ordinal_position,position_in_unique_constraint \
             FROM information_schema.key_column_usage WHERE table_name='parent' \
             ORDER BY constraint_name,ordinal_position",
        )
        .rows,
        vec![
            vec![text("PRIMARY"), text("a"), Cell::Int(1), Cell::Null],
            vec![text("PRIMARY"), text("b"), Cell::Int(2), Cell::Null],
            vec![text("uk_c"), text("c"), Cell::Int(1), Cell::Null],
        ],
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT constraint_name,column_name,ordinal_position,position_in_unique_constraint,\
             referenced_table_name,referenced_column_name \
             FROM information_schema.key_column_usage WHERE table_name='child' \
             AND constraint_name<>'PRIMARY' ORDER BY constraint_name,ordinal_position",
        )
        .rows,
        vec![
            vec![
                text("fk_c"),
                text("c"),
                Cell::Int(1),
                Cell::Int(1),
                text("parent"),
                text("c")
            ],
            vec![
                text("fk_pair"),
                text("a"),
                Cell::Int(1),
                Cell::Int(1),
                text("parent"),
                text("a")
            ],
            vec![
                text("fk_pair"),
                text("b"),
                Cell::Int(2),
                Cell::Int(2),
                text("parent"),
                text("b")
            ],
        ],
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT constraint_name,column_name,refer_column_name,on_delete,on_update \
             FROM mo_catalog.mo_foreign_keys WHERE table_name='child' \
             ORDER BY constraint_name,column_name",
        )
        .rows,
        vec![
            vec![
                text("fk_c"),
                text("c"),
                text("c"),
                text("SET_NULL"),
                text("SET_NULL")
            ],
            vec![
                text("fk_pair"),
                text("a"),
                text("a"),
                text("CASCADE"),
                text("CASCADE")
            ],
            vec![
                text("fk_pair"),
                text("b"),
                text("b"),
                text("CASCADE"),
                text("CASCADE")
            ],
        ],
    );
    let show = sql(&mut s, "SHOW CREATE TABLE child");
    let Cell::Text(ddl) = &show.rows[0][1] else {
        panic!("unexpected SHOW CREATE row")
    };
    assert!(ddl.contains("CONSTRAINT `fk_pair` FOREIGN KEY (`a`,`b`) REFERENCES `parent` (`a`,`b`) ON DELETE CASCADE ON UPDATE CASCADE"));

    sql(&mut s, "UPDATE parent SET a=2,b='two',c=20");
    assert_eq!(
        sql(&mut s, "SELECT a,b,c FROM child").rows,
        vec![vec![Cell::Int(2), text("two"), Cell::Null]],
    );
    assert_eq!(sql(&mut s, "DELETE FROM parent").affected, 2);
    assert!(sql(&mut s, "SELECT * FROM child").rows.is_empty());
}

fn bad_width() -> &'static str {
    "CREATE TABLE bad_width(x VARCHAR(65),FOREIGN KEY(x) REFERENCES parent(b))"
}

#[test]
fn restrict_no_action_set_default_and_statement_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE p(id INT PRIMARY KEY,v INT UNIQUE)");
    sql(&mut s, "INSERT INTO p VALUES(1,10)");
    for (table, action) in [
        ("r", "ON DELETE RESTRICT ON UPDATE RESTRICT"),
        ("n", "ON DELETE NO ACTION ON UPDATE NO ACTION"),
        ("d", "ON DELETE SET DEFAULT ON UPDATE SET DEFAULT"),
    ] {
        sql(
            &mut s,
            &format!(
                "CREATE TABLE {table}(id INT PRIMARY KEY,pid INT DEFAULT 1,v INT,KEY iv(v),\
                 CONSTRAINT fk_{table} FOREIGN KEY(pid) REFERENCES p(id) {action})"
            ),
        );
        sql(&mut s, &format!("INSERT INTO {table} VALUES(1,1,10)"));
    }
    for table in ["r", "n", "d"] {
        assert_eq!(
            s.execute("DELETE FROM p WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1451,
            "{table}"
        );
        assert_eq!(
            s.execute("UPDATE p SET id=2 WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1451,
            "{table}"
        );
        assert_eq!(
            sql(&mut s, &format!("SELECT pid,v FROM {table}")).rows,
            vec![vec![Cell::Int(1), Cell::Int(10)]],
        );
    }
    for table in ["r", "n", "d"] {
        assert_eq!(
            s.execute(&format!("INSERT INTO {table} VALUES(2,99,20)"), &[], false)
                .unwrap_err()
                .code,
            1452,
        );
        assert_eq!(
            s.execute(
                &format!("UPDATE {table} SET pid=99,v=30 WHERE id=1"),
                &[],
                false
            )
            .unwrap_err()
            .code,
            1452,
        );
        assert_eq!(
            sql(&mut s, &format!("SELECT id,pid,v FROM {table}")).rows,
            vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(10)]],
        );
    }
    sql(&mut s, "ALTER TABLE d DROP FOREIGN KEY fk_d");
    sql(&mut s, "INSERT INTO d VALUES(2,99,20)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO p VALUES(3,30)");
    sql(&mut s, "INSERT INTO r VALUES(3,3,30)");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM r").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM p").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM r").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn recursive_and_self_referential_actions_use_final_rows() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE p(id INT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TABLE c(id INT PRIMARY KEY,pid INT UNIQUE,\
         CONSTRAINT fk_c FOREIGN KEY(pid) REFERENCES p(id) ON DELETE CASCADE ON UPDATE CASCADE)",
    );
    sql(
        &mut s,
        "CREATE TABLE g(id INT PRIMARY KEY,cid INT,\
         CONSTRAINT fk_g FOREIGN KEY(cid) REFERENCES c(pid) ON DELETE SET NULL ON UPDATE CASCADE)",
    );
    sql(&mut s, "INSERT INTO p VALUES(1)");
    sql(&mut s, "INSERT INTO c VALUES(1,1)");
    sql(&mut s, "INSERT INTO g VALUES(1,1)");
    sql(&mut s, "UPDATE p SET id=10");
    assert_eq!(
        sql(&mut s, "SELECT pid FROM c").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT cid FROM g").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "DELETE FROM p");
    assert!(sql(&mut s, "SELECT * FROM c").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT cid FROM g").rows,
        vec![vec![Cell::Null]]
    );

    sql(
        &mut s,
        "CREATE TABLE node(id INT PRIMARY KEY,parent_id INT,\
         CONSTRAINT fk_node FOREIGN KEY(parent_id) REFERENCES node(id) ON DELETE CASCADE ON UPDATE CASCADE)",
    );
    sql(&mut s, "INSERT INTO node VALUES(1,NULL),(2,1),(3,2)");
    sql(&mut s, "UPDATE node SET id=10 WHERE id=1");
    assert_eq!(
        sql(&mut s, "SELECT id,parent_id FROM node ORDER BY id").rows,
        vec![
            vec![Cell::Int(2), Cell::Int(10)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(10), Cell::Null],
        ],
    );
    sql(&mut s, "DELETE FROM node WHERE id=10");
    assert!(sql(&mut s, "SELECT * FROM node").rows.is_empty());
}

#[test]
fn multi_table_updates_validate_all_roots_before_writing() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE p(id INT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TABLE c(id INT PRIMARY KEY,pid INT,\
         CONSTRAINT fk_c FOREIGN KEY(pid) REFERENCES p(id) ON UPDATE CASCADE)",
    );
    sql(&mut s, "INSERT INTO p VALUES(1)");
    sql(&mut s, "INSERT INTO c VALUES(1,1)");
    assert_eq!(
        sql(&mut s, "UPDATE p JOIN c ON c.pid=p.id SET p.id=2,c.pid=2").affected,
        2,
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM p").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT pid FROM c").rows,
        vec![vec![Cell::Int(2)]]
    );

    sql(&mut s, "UPDATE p JOIN c ON c.pid=p.id SET p.id=3,c.pid=2");
    assert_eq!(
        sql(&mut s, "SELECT pid FROM c").rows,
        vec![vec![Cell::Int(3)]]
    );
    let error = s
        .execute(
            "UPDATE p JOIN c ON c.pid=p.id SET p.id=4,c.pid=99",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1452);
    assert_eq!(
        sql(&mut s, "SELECT id FROM p").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT pid FROM c").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn alter_foreign_keys_validate_rows_and_matrixflow_drop_flow() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TABLE semantic_entries(id INT PRIMARY KEY,parent_id INT)",
    );
    sql(&mut s, "INSERT INTO parent VALUES(1)");
    sql(&mut s, "INSERT INTO semantic_entries VALUES(1,1),(2,99)");
    assert_eq!(
        s.execute(
            "ALTER TABLE semantic_entries ADD CONSTRAINT fk_semantic FOREIGN KEY(parent_id) REFERENCES parent(id)",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1452,
    );
    sql(&mut s, "DELETE FROM semantic_entries WHERE id=2");
    sql(
        &mut s,
        "ALTER TABLE semantic_entries ADD CONSTRAINT fk_semantic FOREIGN KEY(parent_id) REFERENCES parent(id)",
    );
    let query = "SELECT constraint_name FROM information_schema.referential_constraints \
                 WHERE constraint_schema=DATABASE() AND table_name='semantic_entries'";
    assert_eq!(sql(&mut s, query).rows, vec![vec![text("fk_semantic")]]);
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "ALTER TABLE semantic_entries ADD CONSTRAINT fk_second FOREIGN KEY(parent_id) REFERENCES parent(id)",
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM information_schema.referential_constraints WHERE table_name='semantic_entries'").rows,
        vec![vec![Cell::Int(2)]],
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, query).rows, vec![vec![text("fk_semantic")]]);
    sql(
        &mut s,
        "ALTER TABLE semantic_entries DROP FOREIGN KEY fk_semantic",
    );
    assert!(sql(&mut s, query).rows.is_empty());
    assert!(
        s.execute(
            "ALTER TABLE semantic_entries DROP FOREIGN KEY fk_semantic",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn canonical_volume_file_schema_survives_restart_and_enforces_references() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE IF NOT EXISTS file (\
        file_id VARCHAR(36) PRIMARY KEY COMMENT 'File ID (UUID)',\
        original_name VARCHAR(255) NOT NULL COMMENT 'Original file name',\
        md5 VARCHAR(32) NOT NULL COMMENT 'File MD5 digest',\
        size BIGINT NOT NULL COMMENT 'File size in bytes',\
        ref_count INT NOT NULL DEFAULT 0 COMMENT 'Reference count',\
        live_fork_reference_count BIGINT NOT NULL DEFAULT 0 COMMENT 'Active visible fork membership count',\
        workflow_state_released TINYINT(1) NOT NULL DEFAULT 0 COMMENT 'Case-state reference released exactly once',\
        cleanup_claim_id VARCHAR(36) NOT NULL DEFAULT '' COMMENT 'Exclusive cleanup attempt identity',\
        source VARCHAR(32) NOT NULL DEFAULT 'unknown' COMMENT 'Stable file origin; unknown is reserved for legacy rows',\
        source_session_id VARCHAR(64) NOT NULL DEFAULT '' COMMENT 'Originating runtime conversation/session ID',\
        source_task_id VARCHAR(64) NOT NULL DEFAULT '' COMMENT 'Originating runtime task ID',\
        source_call_id VARCHAR(128) NOT NULL DEFAULT '' COMMENT 'Originating tool call ID',\
        source_tool VARCHAR(64) NOT NULL DEFAULT '' COMMENT 'Originating tool name',\
        content_type VARCHAR(255) NOT NULL DEFAULT 'application/octet-stream' COMMENT 'File MIME type',\
        storage_mode VARCHAR(32) NOT NULL DEFAULT 'managed' COMMENT 'Content storage mode',\
        external_connector_id VARCHAR(64) NOT NULL DEFAULT '' COMMENT 'External files connector',\
        external_uri TEXT COMMENT 'Connector-relative source URI',\
        created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP COMMENT 'Created time',\
        created_by VARCHAR(64) NOT NULL COMMENT 'Creator user ID',\
        updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP COMMENT 'Updated time',\
        INDEX idx_ref_count_created (ref_count, created_at), INDEX idx_md5 (md5))",
    );
    sql(
        &mut s,
        "CREATE TABLE IF NOT EXISTS volume (\
        volume_id BIGINT PRIMARY KEY AUTO_INCREMENT,database_id BIGINT NOT NULL,catalog_id BIGINT NOT NULL,\
        volume_name VARCHAR(255) NOT NULL,comment TEXT,save_path VARCHAR(1024),status TINYINT NOT NULL DEFAULT 1,\
        parent_id BIGINT DEFAULT NULL COMMENT '父Volume ID',deleted BOOLEAN NOT NULL DEFAULT FALSE,\
        deleted_at TIMESTAMP NULL,created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\
        created_by VARCHAR(255) NOT NULL,updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,\
        updated_by VARCHAR(255) NOT NULL,UNIQUE INDEX idx_volume_unique (database_id, volume_name),\
        INDEX idx_database_id (database_id),INDEX idx_catalog_id (catalog_id),INDEX idx_status (status),\
        INDEX idx_parent_id (parent_id),INDEX idx_deleted (deleted),\
        FOREIGN KEY (parent_id) REFERENCES volume(volume_id))",
    );
    sql(
        &mut s,
        "CREATE TABLE IF NOT EXISTS volume_files (\
        id BIGINT AUTO_INCREMENT PRIMARY KEY COMMENT 'Primary key',volume_id BIGINT NOT NULL COMMENT 'Volume ID',\
        file_id VARCHAR(36) NOT NULL COMMENT 'File ID',file_name VARCHAR(255) NOT NULL COMMENT 'File name within the Volume',\
        file_path VARCHAR(1024) NOT NULL DEFAULT '' COMMENT 'File path within the Volume',\
        created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP COMMENT 'Created time',\
        created_by VARCHAR(64) NOT NULL COMMENT 'Creator user ID',\
        updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP COMMENT 'Updated time',\
        updated_by VARCHAR(64) NOT NULL COMMENT 'Updater user ID',revision BIGINT NOT NULL DEFAULT 1,\
        sandbox_path VARCHAR(1024) NOT NULL COMMENT 'Stable POSIX path',\
        UNIQUE KEY uk_volume_file (volume_id, file_id),UNIQUE KEY uk_volume_file_sandbox_path (volume_id, sandbox_path),\
        INDEX idx_file_id (file_id),INDEX idx_volume_id (volume_id),\
        FOREIGN KEY (file_id) REFERENCES file(file_id),FOREIGN KEY (volume_id) REFERENCES volume(volume_id))",
    );
    sql(
        &mut s,
        "INSERT INTO file(file_id,original_name,md5,size,created_by) VALUES('f','name','md5',1,'actor')",
    );
    sql(
        &mut s,
        "INSERT INTO volume(volume_id,database_id,catalog_id,volume_name,created_by,updated_by) VALUES(1,2,3,'root','actor','actor')",
    );
    sql(
        &mut s,
        "INSERT INTO volume(volume_id,database_id,catalog_id,volume_name,parent_id,created_by,updated_by) VALUES(2,2,3,'child',1,'actor','actor')",
    );
    sql(
        &mut s,
        "INSERT INTO volume_files(volume_id,file_id,file_name,created_by,updated_by,sandbox_path) VALUES(2,'f','name','actor','actor','/name')",
    );
    for statement in [
        "INSERT INTO volume_files(volume_id,file_id,file_name,created_by,updated_by,sandbox_path) VALUES(99,'f','bad','actor','actor','/bad')",
        "INSERT INTO volume_files(volume_id,file_id,file_name,created_by,updated_by,sandbox_path) VALUES(2,'missing','bad','actor','actor','/bad')",
        "DELETE FROM file WHERE file_id='f'",
        "DELETE FROM volume WHERE volume_id=1",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert_eq!(sql(&mut s, "SELECT count(*) FROM information_schema.referential_constraints WHERE table_name IN ('volume','volume_files')").rows, vec![vec![Cell::Int(3)]]);
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT volume_id,file_id FROM volume_files").rows,
        vec![vec![Cell::Int(2), text("f")]]
    );
    assert_eq!(sql(&mut s, "SELECT count(*) FROM mo_catalog.mo_foreign_keys WHERE table_name IN ('volume','volume_files')").rows, vec![vec![Cell::Int(3)]]);
    sql(&mut s, "UPDATE volume SET parent_id=NULL WHERE volume_id=2");
    sql(&mut s, "DELETE FROM volume_files");
    sql(&mut s, "DELETE FROM file");
    sql(&mut s, "DELETE FROM volume WHERE volume_id=2");
    sql(&mut s, "DELETE FROM volume WHERE volume_id=1");
}
