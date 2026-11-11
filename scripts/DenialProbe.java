import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;

/** Compares permission errors and unchanged authorization on disposable instances. */
public class DenialProbe {
    static void step(String label, Connection connection, String sql) {
        try (Statement statement = connection.createStatement()) {
            String value = "OK";
            if (statement.execute(sql)) {
                try (ResultSet rows = statement.getResultSet()) {
                    value = rows.next() ? String.valueOf(rows.getString(1)) : "EMPTY";
                }
            }
            System.out.println(label + "\t" + value);
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " "
                + error.getSQLState() + " " + error.getMessage().replace('\n', ' ').replace('\t', ' '));
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account denialprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("denialprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,friend");
                step("user", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("database", admin, "create database d");
                step("table", admin, "create table d.t(id int)");
                step("seed", admin, "insert into d.t values (7)");
                try (Connection actor = OwnershipProbe.connect("denialprobe:actor:worker", "synthetic-user", "")) {
                    step("select-denied", actor, "select * from d.t");
                    step("insert-denied", actor, "insert into d.t values (8)");
                    step("create-table-denied", actor, "create table d.denied(id int)");
                    step("drop-table-denied", actor, "drop table d.t");
                    step("create-database-denied", actor, "create database denied");
                    step("create-user-denied", actor, "create user denied identified by 'synthetic-user'");
                    step("grant-user-denied", actor, "grant create user on account * to friend");
                    step("grant-role-denied", actor, "grant friend to actor");
                    step("role-switch-denied", actor, "set role friend");
                    step("banned-account", admin, "grant create account on account * to friend");
                    step("grant-select", admin, "grant select on table d.t to worker");
                    step("select-granted", actor, "select * from d.t");
                    step("revoke-select", admin, "revoke select on table d.t from worker");
                    step("select-revoked", actor, "select * from d.t");
                }
            }
            step("drop-account", sys, "drop account denialprobe");
        }
    }
}
