import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;

/** Exercises ownership grants on disposable, isolated reference and candidate servers. */
public class OwnershipGrantProbe {
    static void step(String label, Connection connection, String sql) {
        try (Statement statement = connection.createStatement()) {
            statement.execute(sql);
            System.out.println(label + "\tOK");
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState()
                    + " " + error.getMessage().replace('\n', ' '));
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account owngrantprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("owngrantprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,base,recipient");
                step("user", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("recipient-user", admin, "create user nextuser identified by 'synthetic-user' default role recipient");
                step("public-user", admin, "create user publicuser identified by 'synthetic-user'");
                step("db1", admin, "create database d1");
                step("db2", admin, "create database d2");
                step("table1", admin, "create table d1.t1 (id int)");
                step("table2", admin, "create table d1.t2 (id int)");
                step("table3", admin, "create table d2.t1 (id int)");
                step("view", admin, "create view d1.v1 as select * from d1.t1");
                step("use-d1", admin, "use d1");
                step("account-grant", admin, "grant ownership on account * to worker");
                step("account-revoke", admin, "revoke if exists ownership on account * from worker,missing");
                step("account-missing-role", admin, "revoke ownership on account * from worker,missing");
                step("function-grant", admin, "grant ownership on function d1.f to worker");
                step("function-revoke", admin, "revoke if exists ownership on function d1.f from worker,missing");
                step("db-missing", admin, "grant ownership on database missingdb to worker");
                step("table-missing", admin, "grant ownership on table d1.missing to worker");
                step("admin-role", admin, "grant ownership on database * to accountadmin");
                step("public", admin, "grant ownership on database d1 to public");
                step("public-revoke", admin, "revoke ownership on database d1 from public");
                try (Connection actor = OwnershipProbe.connect("owngrantprobe:actor:worker", "synthetic-user", "");
                     Connection next = OwnershipProbe.connect("owngrantprobe:nextuser:recipient", "synthetic-user", "");
                     Connection publicUser = OwnershipProbe.connect("owngrantprobe:publicuser", "synthetic-user", "")) {
                    step("public-grant-again", admin, "grant ownership on database d1 to public");
                    step("public-default-create", publicUser, "create table d1.public_t (id int)");
                    step("public-other-create", actor, "create table d1.public_other_t (id int)");
                    step("public-secondary-enable", actor, "set secondary role all");
                    step("public-secondary-create", actor, "create table d1.public_secondary_t (id int)");
                    step("public-secondary-disable", actor, "set secondary role none");
                    step("public-revoke-again", admin, "revoke ownership on database d1 from public");
                    step("public-default-after-revoke", publicUser, "create table d1.public_after_t (id int)");
                    step("db-before-create", actor, "create table d1.before_t (id int)");
                    step("db-grant-specific", admin, "grant ownership on database d1 to worker");
                    step("db-use", actor, "use d1");
                    step("db-create", actor, "create table d1.actor_t (id int)");
                    step("db-read-existing", actor, "select * from d1.t1");
                    step("db-drop-existing", actor, "drop table d1.t2");
                    step("db-other-denied", actor, "create table d2.before_t (id int)");
                    step("db-delegate-ownership", actor, "grant ownership on database d1 to recipient");
                    step("db-delegate-create", actor, "grant create table on database d1 to recipient");
                    step("db-delegate-all", actor, "grant all on database d1 to recipient");
                    step("db-revoke-actor", actor, "revoke ownership on database d1 from recipient");
                    step("db-recipient-create", next, "create table d1.recipient_t (id int)");
                    step("db-grant-option", admin, "grant ownership on database d1 to worker with grant option");
                    step("db-delegate-option", actor, "grant ownership on database d1 to recipient");
                    step("db-clear-option", admin, "grant ownership on database d1 to worker");
                    step("db-option-cleared", actor, "grant ownership on database d1 to recipient");
                    step("db-revoke-recipient", admin, "revoke ownership on database d1 from recipient");
                    step("db-revoke-specific", admin, "revoke ownership on database d1 from worker");
                    step("db-after-revoke", actor, "create table d1.after_t (id int)");
                    step("db-all-option-grant", admin, "grant all on database d1 to worker with grant option");
                    step("db-all-option-ownership", actor, "grant ownership on database d1 to recipient");
                    step("db-all-option-revoke", admin, "revoke all on database d1 from worker");
                    step("db-star", admin, "grant ownership on database * to worker");
                    step("db-star-create-d2", actor, "create table d2.star_t (id int)");
                    step("db-star-delegate", actor, "grant ownership on database d1 to recipient");
                    step("db-star-mismatch-revoke", admin, "revoke ownership on database *.* from worker");
                    step("db-star-after-mismatch", actor, "create table d2.star2_t (id int)");
                    step("db-star-revoke", admin, "revoke ownership on database * from worker");
                    step("db-star-after-revoke", actor, "create table d2.star3_t (id int)");
                    step("db-star-option", admin, "grant ownership on database * to worker with grant option");
                    step("db-star-option-delegate", actor, "grant ownership on database d1 to recipient");
                    step("db-star-option-revoke", admin, "revoke ownership on database * from worker");
                    step("table-before", actor, "select * from d1.t1");
                    step("table-grant-specific", admin, "grant ownership on table d1.t1 to worker");
                    step("table-select", actor, "select * from d1.t1");
                    step("table-insert", actor, "insert into d1.t1 values (1)");
                    step("table-other-denied", actor, "select * from d2.t1");
                    step("table-delegate", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-delegate-select", actor, "grant select on table d1.t1 to recipient");
                    step("table-recipient", next, "select * from d1.t1");
                    step("table-option", admin, "grant ownership on table d1.t1 to worker with grant option");
                    step("table-delegate-option", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-clear-option", admin, "grant ownership on table d1.t1 to worker");
                    step("table-option-cleared", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-revoke-specific", admin, "revoke ownership on table d1.t1 from worker");
                    step("table-after-revoke", actor, "select * from d1.t1");
                    step("table-all-option-grant", admin, "grant all on table d1.t1 to worker with grant option");
                    step("table-all-option-ownership", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-all-option-revoke", admin, "revoke all on table d1.t1 from worker");
                    step("table-local", admin, "grant ownership on table t1 to worker");
                    step("table-qualified-revoke", admin, "revoke ownership on table d1.t1 from worker");
                    step("table-local-after-mismatch", actor, "select * from d1.t1");
                    step("table-local-revoke", admin, "revoke ownership on table t1 from worker");
                    step("table-local-after-revoke", actor, "select * from d1.t1");
                    step("table-db-star", admin, "grant ownership on table d1.* to worker");
                    step("table-db-star-select", actor, "select * from d1.t1");
                    step("table-db-star-other", actor, "select * from d2.t1");
                    step("table-db-star-delegate", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-db-star-mismatch", admin, "revoke ownership on table * from worker");
                    step("table-db-star-after-mismatch", actor, "select * from d1.t1");
                    step("table-db-star-revoke", admin, "revoke ownership on table d1.* from worker");
                    step("table-db-star-option", admin, "grant ownership on table d1.* to worker with grant option");
                    step("table-db-star-option-delegate", actor, "grant ownership on table d1.t1 to recipient");
                    step("table-db-star-option-revoke", admin, "revoke ownership on table d1.* from worker");
                    step("table-global", admin, "grant ownership on table *.* to worker");
                    step("table-global-select", actor, "select * from d2.t1");
                    step("table-global-revoke", admin, "revoke ownership on table *.* from worker");
                    step("table-global-after-revoke", actor, "select * from d2.t1");
                    step("view-grant", admin, "grant ownership on view d1.v1 to worker");
                    step("view-select", actor, "select * from d1.v1");
                    step("view-revoke", admin, "revoke ownership on view d1.v1 from worker");
                    step("create-table-base", admin, "grant create table on database d1 to base");
                    step("base-to-worker", admin, "grant base to worker");
                    step("switch-base", admin, "grant base to actor");
                    step("actor-base", actor, "set role base");
                    step("base-create", actor, "create table d1.base_owned (id int)");
                    step("base-creator-ownership-grant", actor, "grant ownership on table d1.base_owned to recipient");
                    step("actor-worker", actor, "set role worker");
                    step("inherited-owner-read", actor, "select * from d1.base_owned");
                    step("inherited-owner-grant", actor, "grant select on table d1.base_owned to recipient");
                    step("creator-revoke", admin, "revoke ownership on table d1.base_owned from base");
                    step("creator-after-revoke", actor, "select * from d1.base_owned");
                }
            }
            step("drop-account", sys, "drop account owngrantprobe");
        }
    }
}
