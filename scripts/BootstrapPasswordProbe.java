import java.sql.Connection;
import java.sql.SQLException;

public class BootstrapPasswordProbe {
    static Connection login(String label, String user, String password) {
        try {
            Connection conn = OwnershipProbe.connect(user, password, "");
            System.out.println(label + "\tOK");
            return conn;
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
            return null;
        }
    }

    static void step(String label, Connection conn, String sql) {
        if (conn == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, conn, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        String name = args[1];
        String original = System.getenv("PROBE_PASSWORD");
        try (Connection sys = login("login-plain-old", name, original)) {
            Connection explicit = login("login-system-old", "sys:" + name, original);
            Connection admin = login("login-admin-old", "sys:" + name + ":moadmin", original);
            Connection publicRole = login("login-public-old", "sys:" + name + ":public", original);
            step("public-create-role", publicRole, "create role bootstrap_forbidden");
            step("bootstrap-duplicate-user", sys, "create user " + name + " identified by 'synthetic-other'");
            step("bootstrap-drop-user", sys, "drop user " + name);
            step("change-bootstrap", sys, "alter user " + name + " identified by 'synthetic-new'");
            step("existing-connection", sys, "select 1");
            Connection oldPlain = login("login-plain-old-after", name, original);
            Connection newPlain = login("login-plain-new", name, "synthetic-new");
            Connection oldExplicit = login("login-system-old-after", "sys:" + name, original);
            Connection newExplicit = login("login-system-new", "sys:" + name, "synthetic-new");
            Connection newAdmin = login("login-admin-new", "sys:" + name + ":moadmin", "synthetic-new");
            Connection newPublic = login("login-public-new", "sys:" + name + ":public", "synthetic-new");
            step("restore-bootstrap", sys, "alter user " + name + " identified by '" + original.replace("'", "''") + "'");
            for (Connection c : new Connection[]{explicit, admin, publicRole, oldPlain, newPlain, oldExplicit, newExplicit, newAdmin, newPublic}) {
                if (c != null) c.close();
            }
        }
    }
}
