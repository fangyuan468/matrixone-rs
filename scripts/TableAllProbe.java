import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;

/** Compares table ALL and delegation on isolated synthetic instances. */
public class TableAllProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) {
            System.out.println(label + "\tNOT_EXECUTED");
            return;
        }
        try (Statement statement = connection.createStatement()) {
            statement.execute(sql);
            System.out.println(label + "\tOK");
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState());
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account taballprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("taballprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,base,recipient");
                step("user", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("recipient-user", admin, "create user nextuser identified by 'synthetic-user' default role recipient");
                step("db1", admin, "create database d1");
                step("db2", admin, "create database d2");
                step("table1", admin, "create table d1.t1 (id int)");
                step("table2", admin, "create table d1.t2 (id int)");
                step("table3", admin, "create table d2.t1 (id int)");
                step("seed", admin, "insert into d1.t1 values (1)");
                step("create-table-grant", admin, "grant create table on database d1 to worker");
                step("grant-missing-db", admin, "grant all on table missingdb.* to worker");
                step("grant-missing-table", admin, "grant all on table d1.missing to worker");
                step("revoke-missing", admin, "revoke if exists all on table d1.missing from worker");
                try (Connection actor = OwnershipProbe.connect("taballprobe:actor:worker", "synthetic-user", "");
                     Connection next = OwnershipProbe.connect("taballprobe:nextuser:recipient", "synthetic-user", "")) {
                    step("owner-create", actor, "create table d1.owned (id int)");
                    step("owner-delegate", actor, "grant all on table d1.owned to recipient");
                    step("owner-recipient-insert", next, "insert into d1.owned values (7)");
                    step("before-select", actor, "select * from d1.t1");
                    step("grant-specific", admin, "grant all on table d1.t1 to worker");
                    step("after-select", actor, "select * from d1.t1");
                    step("after-insert", actor, "insert into d1.t1 values (2)");
                    step("after-update", actor, "update d1.t1 set id=3 where id=2");
                    step("after-delete", actor, "delete from d1.t1 where id=3");
                    step("other-table-denied", actor, "select * from d1.t2");
                    step("other-db-denied", actor, "select * from d2.t1");
                    step("revoke-component", admin, "revoke select on table d1.t1 from worker");
                    step("select-after-component", actor, "select * from d1.t1");
                    step("delegate-no-option", actor, "grant all on table d1.t1 to recipient");
                    step("grant-option", admin, "grant all on table d1.t1 to worker with grant option");
                    step("delegate-specific", actor, "grant all on table d1.t1 to recipient with grant option");
                    step("delegate-select", actor, "grant select on table d1.t1 to recipient");
                    step("delegate-broad-denied", actor, "grant all on table d1.* to recipient");
                    step("delegate-other-denied", actor, "grant all on table d1.t2 to recipient");
                    step("revoke-specific-denied", actor, "revoke all on table d1.t1 from recipient");
                    step("recipient-select", next, "select * from d1.t1");
                    step("clear-option", admin, "grant all on table d1.t1 to worker");
                    step("delegate-cleared", actor, "grant all on table d1.t1 to recipient");
                    step("revoke-specific", admin, "revoke all on table d1.t1 from worker");
                    step("after-revoke", actor, "select * from d1.t1");
                    step("recipient-after-revoke", next, "select * from d1.t1");
                    step("grant-db-star", admin, "grant all on table d1.* to worker with grant option");
                    step("db-star-table1", actor, "select * from d1.t1");
                    step("db-star-table2", actor, "select * from d1.t2");
                    step("db-star-other", actor, "select * from d2.t1");
                    step("db-star-delegate-table", actor, "grant all on table d1.t2 to recipient");
                    step("db-star-delegate-global", actor, "grant all on table *.* to recipient");
                    step("revoke-db-star", admin, "revoke all on table d1.* from worker");
                    step("grant-global", admin, "grant all on table *.* to worker with grant option");
                    step("global-other-db", actor, "select * from d2.t1");
                    step("global-delegate-specific", actor, "grant all on table d2.t1 to recipient");
                    step("revoke-global", admin, "revoke all on table *.* from worker");
                    step("global-revoked", actor, "select * from d2.t1");
                    step("admin-use-d1", admin, "use d1");
                    step("grant-local", admin, "grant all on table t1 to worker");
                    step("grant-qualified", admin, "grant all on table d1.t1 to worker");
                    step("revoke-qualified", admin, "revoke all on table d1.t1 from worker");
                    step("local-still-granted", actor, "select * from d1.t1");
                    step("revoke-local", admin, "revoke all on table t1 from worker");
                    step("local-removed", actor, "select * from d1.t1");
                    step("grant-base", admin, "grant all on table d1.t1 to base with grant option");
                    step("inherit-base", admin, "grant base to worker");
                    step("inherited-select", actor, "select * from d1.t1");
                    step("inherited-delegate", actor, "grant all on table d1.t1 to recipient");
                    step("remove-inheritance", admin, "revoke base from worker");
                    step("after-uninherit", actor, "select * from d1.t1");
                    step("secondary-grant", admin, "grant base to actor");
                    step("secondary-disabled", actor, "select * from d1.t1");
                    step("secondary-on", actor, "set secondary role all");
                    step("secondary-select", actor, "select * from d1.t1");
                    step("secondary-delegate", actor, "grant all on table d1.t1 to recipient");
                    step("secondary-off", actor, "set secondary role none");
                    step("base-create-grant", admin, "grant create table on database d1 to base");
                    step("switch-base", actor, "set role base");
                    step("base-owns-table", actor, "create table d1.owned_base (id int)");
                    step("switch-worker", actor, "set role worker");
                    step("inherit-owner", admin, "grant base to worker");
                    step("owner-inherited-delegate", actor, "grant all on table d1.owned_base to recipient");
                    step("owner-uninherit", admin, "revoke base from worker");
                    step("owner-disabled-delegate", actor, "grant all on table d1.owned_base to recipient");
                    step("owner-secondary-on", actor, "set secondary role all");
                    step("owner-secondary-delegate", actor, "grant all on table d1.owned_base to recipient");
                    step("owner-secondary-off", actor, "set secondary role none");
                    step("drop-table", admin, "drop table d1.t1");
                    step("recreate-table", admin, "create table d1.t1 (id int)");
                    step("after-recreate", next, "select * from d1.t1");
                }
            }
            step("drop-account", sys, "drop account taballprobe");
        }
    }
}
