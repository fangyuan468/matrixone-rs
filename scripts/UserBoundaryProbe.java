import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;

/** Checks failed user DDL against isolated MO and mors, including reconnects. */
public class UserBoundaryProbe {
    static void step(String label, Connection connection, String sql) {
        try (Statement statement = connection.createStatement()) {
            statement.execute(sql);
            System.out.println(label + "\tOK");
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " "
                + error.getSQLState() + " " + error.getMessage().replace('\n', ' ').replace('\t', ' '));
        }
    }

    static Connection login(String label, String user, String password) {
        try {
            Connection connection = OwnershipProbe.connect(user, password, "");
            System.out.println(label + "\tOK");
            return connection;
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState());
            return null;
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account userboundary admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("userboundary:admin", "synthetic-admin", "")) {
                step("users", admin, "create user alice identified by 'synthetic-a', bob identified by 'synthetic-b'");
                step("multiple", admin, "alter user alice identified by 'synthetic-new-a', bob identified by 'synthetic-new-b'");
                step("multiple-if-exists", admin, "alter user if exists alice identified by 'synthetic-new-a', missing identified by 'synthetic-new-b'");
                try (Connection a = login("alice-old", "userboundary:alice", "synthetic-a");
                     Connection b = login("bob-old", "userboundary:bob", "synthetic-b");
                     Connection aNew = login("alice-new-rejected", "userboundary:alice", "synthetic-new-a");
                     Connection bNew = login("bob-new-rejected", "userboundary:bob", "synthetic-new-b")) {
                    if (a != null) step("unprivileged-multiple", a, "alter user alice identified by 'synthetic-new-a', bob identified by 'synthetic-new-b'");
                }
                step("comma-password", admin, "alter user alice identified by 'synthetic,a'");
                try (Connection a = login("comma-password-login", "userboundary:alice", "synthetic,a")) { }
                step("missing", admin, "alter user missing identified by 'synthetic'");
                step("missing-if-exists", admin, "alter user if exists missing identified by 'synthetic'");
                step("tenant-admin-role", admin, "create user bad_a identified by 'synthetic', bad_b identified by 'synthetic' default role accountadmin");
                step("tenant-users-absent", admin, "create user bad_a identified by 'synthetic', bad_b identified by 'synthetic'");
                step("tenant-foreign-admin-role", admin, "create user bad_c identified by 'synthetic' default role moadmin");
            }
            step("system-admin-role", sys, "create user bad_sys_a identified by 'synthetic', bad_sys_b identified by 'synthetic' default role moadmin");
            step("system-users-absent", sys, "create user bad_sys_a identified by 'synthetic', bad_sys_b identified by 'synthetic'");
            step("system-foreign-admin-role", sys, "create user bad_sys_c identified by 'synthetic' default role accountadmin");
            step("drop-system-users", sys, "drop user if exists bad_sys_a, bad_sys_b, bad_sys_c");
            step("drop-account", sys, "drop account userboundary");
        }
    }
}
