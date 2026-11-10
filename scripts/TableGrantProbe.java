import java.sql.Connection;

public class TableGrantProbe {
    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account tablegrant admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("tablegrant:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,base");
                step("user", admin, "create user work identified by 'synthetic-user' default role worker");
                step("database-1", admin, "create database d1");
                step("database-2", admin, "create database d2");
                step("table-1", admin, "create table d1.t1 (a int)");
                step("table-2", admin, "create table d1.t2 (a int)");
                step("table-3", admin, "create table d2.t1 (a int)");
                step("seed", admin, "insert into d1.t1 values (1)");
                try (Connection user = OwnershipProbe.connect("tablegrant:work:worker", "synthetic-user", "")) {
                    step("before-select", user, "select a from d1.t1");
                    step("before-insert", user, "insert into d1.t1 values (2)");
                    step("missing-table", admin, "grant select on table d1.missing to worker");
                    step("missing-database", admin, "grant select on table missing.* to worker");
                    step("grant-select", admin, "grant select on table d1.t1 to worker");
                    step("after-select", user, "select a from d1.t1");
                    step("other-table-denied", user, "select a from d1.t2");
                    step("still-no-insert", user, "insert into d1.t1 values (2)");
                    step("grant-writes", admin, "grant insert,update,delete on table d1.t1 to worker");
                    step("insert", user, "insert into d1.t1 values (2)");
                    step("update", user, "update d1.t1 set a=3 where a=2");
                    step("delete", user, "delete from d1.t1 where a=3");
                    step("revoke-writes", admin, "revoke insert,update,delete on table d1.t1 from worker");
                    step("insert-revoked", user, "insert into d1.t1 values (2)");
                    step("select-retained", user, "select a from d1.t1");
                    step("revoke-select", admin, "revoke select on table d1.t1 from worker");
                    step("select-revoked", user, "select a from d1.t1");
                    step("use-d1", admin, "use d1");
                    step("grant-current-star", admin, "grant select on table * to worker");
                    step("current-star-same-db", user, "select a from d1.t2");
                    step("current-star-other-db", user, "select a from d2.t1");
                    step("revoke-current-star", admin, "revoke select on table * from worker");
                    step("grant-db-star", admin, "grant select on table d2.* to worker");
                    step("db-star-same-db", user, "select a from d2.t1");
                    step("db-star-other-db", user, "select a from d1.t1");
                    step("revoke-db-star", admin, "revoke select on table d2.* from worker");
                    step("cross-grant-current", admin, "grant select on table * to worker");
                    step("cross-grant-d1", admin, "grant select on table d1.* to worker");
                    step("cross-revoke-d1", admin, "revoke select on table d1.* from worker");
                    step("cross-after-revoke-d1", user, "select a from d1.t1");
                    step("cross-revoke-current", admin, "revoke select on table * from worker");
                    step("cross-after-revoke-current", user, "select a from d1.t1");
                    step("grant-global-star", admin, "grant select on table *.* to worker");
                    step("global-star-db1", user, "select a from d1.t1");
                    step("global-star-db2", user, "select a from d2.t1");
                    step("revoke-global-star", admin, "revoke select on table *.* from worker");
                    step("grant-only-update", admin, "grant update on table d1.t1 to worker");
                    step("only-update-with-predicate", user, "update d1.t1 set a=4 where a=1");
                    step("revoke-only-update", admin, "revoke update on table d1.t1 from worker");
                    step("cross-grant-qualified", admin, "grant select on table d1.t1 to worker");
                    step("cross-grant-local", admin, "grant select on table t1 to worker");
                    step("cross-revoke-local", admin, "revoke select on table t1 from worker");
                    step("cross-after-revoke-local", user, "select a from d1.t1");
                    step("cross-revoke-qualified", admin, "revoke select on table d1.t1 from worker");
                    step("cross-after-revoke-qualified", user, "select a from d1.t1");
                    step("grant-local-name", admin, "grant select on table t1 to base");
                    step("grant-inheritance", admin, "grant base to worker");
                    step("inherited", user, "select a from d1.t1");
                    step("inherited-other", user, "select a from d2.t1");
                    step("drop-recreate", admin, "drop table d1.t1");
                    step("recreate", admin, "create table d1.t1 (a int)");
                    step("after-recreate", user, "select a from d1.t1");
                    step("atomic-unknown-role", admin, "grant select on table d1.t1 to worker,missing");
                    step("after-atomic-error", user, "select a from d1.t1");
                }
            }
            step("drop-account", sys, "drop account tablegrant");
        }
    }
}
