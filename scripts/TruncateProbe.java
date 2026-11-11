import java.sql.Connection;

/** Exercises truncate, privileges, transactions and identity on disposable instances. */
public class TruncateProbe {
    static void step(String name, Connection connection, String sql) {
        OwnershipProbe.step(name, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account truncprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("truncprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,reader");
                step("actor", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("observer", admin, "create user observer identified by 'synthetic-user' default role reader");
                step("db", admin, "create database d");
                step("table", admin, "create table d.t (id int)");
                step("seed", admin, "insert into d.t values (42)");
                step("read-grant", admin, "grant select on table d.t to reader");
                try (Connection actor = OwnershipProbe.connect("truncprobe:actor:worker", "synthetic-user", "");
                     Connection reader = OwnershipProbe.connect("truncprobe:observer:reader", "synthetic-user", "")) {
                    step("denied", actor, "truncate table d.t");
                    step("delete-grant", admin, "grant delete on table d.t to worker");
                    step("delete-denied", actor, "truncate table d.t");
                    step("all-grant", admin, "grant all on table d.t to worker");
                    step("all-truncate", actor, "truncate table d.t");
                    step("read-after-truncate", reader, "select id from d.t");
                    step("reinsert", admin, "insert into d.t values (43)");
                    step("grant-preserved", reader, "select id from d.t");
                    step("revoke-all", admin, "revoke all on table d.t from worker");
                    step("after-revoke-denied", actor, "truncate table d.t");
                    step("create-grant", admin, "grant create table on database d to worker");
                    step("owner-create", actor, "create table d.owned (id int)");
                    step("owner-insert", actor, "insert into d.owned values (1)");
                    step("owner-truncate", actor, "truncate d.owned");
                    step("owner-empty", actor, "select id from d.owned");
                }
                step("tx-table", admin, "create table d.tx (id int)");
                step("tx-seed", admin, "insert into d.tx values (1)");
                step("begin", admin, "begin");
                step("tx-truncate", admin, "truncate table d.tx");
                step("tx-inside", admin, "select id from d.tx");
                step("rollback", admin, "rollback");
                step("tx-after", admin, "select id from d.tx");
                step("seq-table", admin, "create table d.seq (id int auto_increment primary key) auto_increment=7");
                step("seq-insert", admin, "insert into d.seq values (null)");
                step("seq-before", admin, "select id from d.seq");
                step("seq-truncate", admin, "truncate table d.seq");
                step("seq-reinsert", admin, "insert into d.seq values (null)");
                step("seq-after", admin, "select id from d.seq");
                step("seq-tx-begin", admin, "begin");
                step("seq-tx-truncate", admin, "truncate table d.seq");
                step("seq-tx-insert", admin, "insert into d.seq values (null)");
                step("seq-tx-insert-id", admin, "select last_insert_id()");
                step("seq-tx-rollback", admin, "rollback");
                step("seq-tx-row-after", admin, "select id from d.seq");
                step("seq-tx-insert-after", admin, "insert into d.seq values (null)");
                step("seq-tx-insert-id-after", admin, "select last_insert_id()");
            }
            step("drop-account", sys, "drop account truncprobe");
        }
    }
}
