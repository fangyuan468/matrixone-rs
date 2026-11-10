import java.sql.Connection;
import java.sql.SQLException;

public class PasswordProbe {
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
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-a", sys, "create account pwd_a admin_name root identified by 'synthetic-old'");
            step("create-b", sys, "create account pwd_b admin_name root identified by 'synthetic-old'");
            Connection a = login("login-admin-old", "pwd_a:root", "synthetic-old");
            Connection b = login("login-other-tenant", "pwd_b:root", "synthetic-old");
            step("create-users", a, "create user alice identified by 'synthetic-a', bob identified by 'synthetic-b'");
            Connection alice = login("login-alice", "pwd_a:alice", "synthetic-a");
            Connection bob = login("login-bob", "pwd_a:bob", "synthetic-b");
            step("change-admin", a, "alter user 'root' identified by 'synthetic-new'");
            step("existing-admin", a, "select 1");
            Connection oldAdmin = login("login-admin-old-after-change", "pwd_a:root", "synthetic-old");
            Connection newAdmin = login("login-admin-new", "pwd_a:root", "synthetic-new");
            Connection explicitAdmin = login("login-admin-explicit-role", "pwd_a:root:accountadmin", "synthetic-new");
            Connection otherAdmin = login("login-other-after-change", "pwd_b:root", "synthetic-old");
            step("admin-change-alice", a, "alter user 'alice' identified by 'synthetic-a2'");
            step("existing-alice", alice, "select 1");
            Connection oldAlice = login("login-alice-old", "pwd_a:alice", "synthetic-a");
            Connection newAlice = login("login-alice-new", "pwd_a:alice", "synthetic-a2");
            step("bob-self-change", bob, "alter user bob identified by 'synthetic-b2'");
            Connection oldBob = login("login-bob-old", "pwd_a:bob", "synthetic-b");
            Connection newBob = login("login-bob-new", "pwd_a:bob", "synthetic-b2");
            step("alice-change-bob", alice, "alter user bob identified by 'synthetic-forbidden'");
            step("alice-change-admin", alice, "alter user root identified by 'synthetic-forbidden'");
            step("missing-user", a, "alter user missing identified by 'synthetic'");
            step("missing-if-exists", a, "alter user if exists missing identified by 'synthetic'");
            step("empty-password", a, "alter user alice identified by ''");
            step("unsupported-lock", a, "alter user alice identified by 'synthetic-forbidden' lock");
            Connection unchangedAlice = login("login-alice-after-bad-sql", "pwd_a:alice", "synthetic-a2");
            step("create-system-user", sys, "create user sys_pwd identified by 'synthetic-old'");
            step("change-system-user", sys, "alter user sys_pwd identified by 'synthetic-new'");
            Connection sysOld = login("login-system-old", "sys:sys_pwd", "synthetic-old");
            Connection sysNew = login("login-system-new", "sys:sys_pwd", "synthetic-new");
            step("cleanup-system-user", sys, "drop user if exists sys_pwd");
            for (Connection c : new Connection[]{a, b, alice, bob, oldAdmin, newAdmin, explicitAdmin, otherAdmin, oldAlice, newAlice, oldBob, newBob, unchangedAlice, sysOld, sysNew}) {
                if (c != null) c.close();
            }
            step("drop-a", sys, "drop account pwd_a");
            step("drop-b", sys, "drop account pwd_b");
        }
    }
}
