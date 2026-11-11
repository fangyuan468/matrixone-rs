import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;

/** Tests database ALL scope and delegation on disposable synthetic instances. */
public class DatabaseAllProbe {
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
            step("account", sys, "create account dballprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("dballprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,base,recipient");
                step("user", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("recipient-user", admin, "create user nextuser identified by 'synthetic-user' default role recipient");
                step("secure-db", admin, "create database securedb");
                step("other-db", admin, "create database otherdb");
                step("read-table", admin, "create table securedb.read_t (id int)");
                step("drop-table", admin, "create table securedb.drop_t (id int)");
                step("other-table", admin, "create table otherdb.drop_t (id int)");
                step("grant-missing-db", admin, "grant all on database missingdb to worker");
                step("revoke-missing-db", admin, "revoke if exists all on database missingdb from worker");
                try (Connection actor = OwnershipProbe.connect("dballprobe:actor:worker", "synthetic-user", "");
                     Connection next = OwnershipProbe.connect("dballprobe:nextuser:recipient", "synthetic-user", "")) {
                    step("use-before", actor, "use securedb");
                    step("show-before", actor, "show tables");
                    step("grant-specific", admin, "grant all on database securedb to worker");
                    step("use-after-db-all", actor, "use securedb");
                    step("grant-connect", admin, "grant connect on account * to worker");
                    step("use-after-connect", actor, "use securedb");
                    step("show-specific", actor, "show tables");
                    step("create-specific", actor, "create table securedb.actor_t (id int)");
                    step("drop-specific", actor, "drop table securedb.drop_t");
                    step("read-specific", actor, "select * from securedb.read_t");
                    step("insert-specific", actor, "insert into securedb.read_t values (1)");
                    step("update-specific", actor, "update securedb.read_t set id = 2");
                    step("delete-specific", actor, "delete from securedb.read_t");
                    step("drop-db-specific", actor, "drop database securedb");
                    step("create-other-denied", actor, "create table otherdb.denied_t (id int)");
                    step("drop-other-denied", actor, "drop table otherdb.drop_t");
                    step("delegate-no-option", actor, "grant all on database securedb to recipient");
                    step("grant-option", admin, "grant all on database securedb to worker with grant option");
                    step("delegate-specific", actor, "grant all on database securedb to recipient with grant option");
                    step("delegate-create", actor, "grant create table on database securedb to recipient");
                    step("delegate-drop", actor, "grant drop table on database securedb to recipient");
                    step("delegate-show", actor, "grant show tables on database securedb to recipient");
                    step("delegate-broad-denied", actor, "grant all on database * to recipient");
                    step("delegate-other-denied", actor, "grant all on database otherdb to recipient");
                    step("delegate-data-denied", actor, "grant select on table securedb.read_t to recipient");
                    step("revoke-specific-denied", actor, "revoke all on database securedb from recipient");
                    step("next-create", next, "create table securedb.next_t (id int)");
                    step("clear-option", admin, "grant all on database securedb to worker");
                    step("delegate-cleared", actor, "grant all on database securedb to recipient");
                    step("revoke-specific", admin, "revoke all on database securedb from worker");
                    step("create-after-revoke", actor, "create table securedb.denied_after (id int)");
                    step("next-after-revoke", next, "create table securedb.next_after (id int)");
                    step("grant-wildcard", admin, "grant all on database * to worker");
                    step("create-wildcard", actor, "create table otherdb.wild_t (id int)");
                    step("revoke-other-spelling", admin, "revoke all on database *.* from worker");
                    step("after-other-spelling", actor, "create table otherdb.after_other_spelling (id int)");
                    step("revoke-wildcard", admin, "revoke all on database * from worker");
                    step("after-wildcard-revoke", actor, "create table otherdb.after_revoke (id int)");
                    step("grant-base", admin, "grant all on database securedb to base with grant option");
                    step("inherit-base", admin, "grant base to worker");
                    step("inherited-create", actor, "create table securedb.inherited_t (id int)");
                    step("inherited-delegate", actor, "grant all on database securedb to recipient");
                    step("remove-inheritance", admin, "revoke base from worker");
                    step("after-uninherit", actor, "create table securedb.denied_uninherit (id int)");
                    step("grant-secondary", admin, "grant base to actor");
                    step("secondary-disabled", actor, "create table securedb.denied_secondary (id int)");
                    step("secondary-on", actor, "set secondary role all");
                    step("secondary-create", actor, "create table securedb.secondary_t (id int)");
                    step("secondary-delegate", actor, "grant all on database securedb to recipient");
                    step("secondary-off", actor, "set secondary role none");
                }
            }
            step("drop-account", sys, "drop account dballprobe");
        }
    }
}
