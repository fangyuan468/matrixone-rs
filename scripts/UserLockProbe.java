import java.sql.Connection;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;

public class UserLockProbe {
    static final List<Connection> opened = new ArrayList<>();

    static Connection login(String label, String user, String password) {
        try {
            Connection conn = OwnershipProbe.connect(user, password, "");
            opened.add(conn);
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
        String boot = args[1];
        String original = System.getenv("PROBE_PASSWORD");
        Connection sys = login("bootstrap-initial", boot, original);
        step("create-a", sys, "create account lk_a admin_name root identified by 'synthetic-admin'");
        step("create-b", sys, "create account lk_b admin_name root identified by 'synthetic-admin'");
        Connection a = login("admin-a-initial", "lk_a:root", "synthetic-admin");
        Connection b = login("admin-b-initial", "lk_b:root", "synthetic-admin");
        step("create-alice", a, "create user alice identified by 'synthetic-old'");
        step("create-b-alice", b, "create user alice identified by 'synthetic-old'");
        step("create-operator", a, "create user op identified by 'synthetic-op'");
        step("create-role", a, "create role operator");
        step("grant-alter", a, "grant alter user on account * to operator");
        step("grant-role", a, "grant operator to op");
        Connection alice = login("alice-initial", "lk_a:alice", "synthetic-old");
        Connection operator = login("operator-initial", "lk_a:op:operator", "synthetic-op");
        step("password-plus-lock", a, "alter user alice identified by 'synthetic-new' lock");
        login("alice-after-rejected-combination", "lk_a:alice", "synthetic-old");
        login("alice-new-after-rejected-combination", "lk_a:alice", "synthetic-new");
        step("empty-password-plus-lock", a, "alter user alice identified by '' lock");
        login("alice-after-empty-password-lock", "lk_a:alice", "synthetic-old");
        step("unlock-after-empty-password-lock", a, "alter user alice unlock");
        step("alice-lock", a, "alter user alice lock");
        step("alice-lock-again", a, "alter user alice lock");
        step("alice-status-locked", a, "select status from mo_catalog.mo_user where user_name='alice'");
        login("alice-locked", "lk_a:alice", "synthetic-old");
        login("alice-locked-explicit-public", "lk_a:alice:public", "synthetic-old");
        login("other-tenant-alice", "lk_b:alice", "synthetic-old");
        step("alice-existing-session", alice, "select 1");
        step("unlock-with-password", a, "alter user alice identified by 'synthetic-new' unlock");
        step("alice-status-unlocked", a, "select status from mo_catalog.mo_user where user_name='alice'");
        login("alice-old-after-combo-unlock", "lk_a:alice", "synthetic-old");
        login("alice-new-after-combo-unlock", "lk_a:alice", "synthetic-new");
        step("alice-unlock-again", a, "alter user alice unlock");
        step("operator-lock-alice", operator, "alter user alice lock");
        step("change-while-locked", a, "alter user alice identified by 'synthetic-new'");
        login("alice-locked-after-change-old", "lk_a:alice", "synthetic-old");
        login("alice-locked-after-change-new", "lk_a:alice", "synthetic-new");
        step("operator-unlock-alice", operator, "alter user alice unlock");
        login("alice-old-after-change", "lk_a:alice", "synthetic-old");
        login("alice-new-after-change", "lk_a:alice", "synthetic-new");
        step("operator-lock-admin", operator, "alter user root lock");
        login("admin-after-operator-attempt", "lk_a:root", "synthetic-admin");
        step("missing-lock", a, "alter user missing lock");
        step("missing-if-exists", a, "alter user if exists missing lock");
        step("admin-lock-self", a, "alter user root lock");
        login("admin-locked-implicit", "lk_a:root", "synthetic-admin");
        login("admin-locked-explicit", "lk_a:root:accountadmin", "synthetic-admin");
        step("admin-existing-session", a, "select 1");
        step("admin-unlock-self", a, "alter user root unlock");
        login("admin-unlocked", "lk_a:root", "synthetic-admin");
        step("alice-lock-before-drop", a, "alter user alice lock");
        step("alice-drop-locked", a, "drop user alice");
        step("alice-recreate", a, "create user alice identified by 'synthetic-recreated'");
        login("alice-recreated", "lk_a:alice", "synthetic-recreated");
        step("bootstrap-lock-self", sys, "alter user " + boot + " lock");
        login("bootstrap-locked-plain", boot, original);
        login("bootstrap-locked-system", "sys:" + boot, original);
        step("bootstrap-existing-session", sys, "select 1");
        step("bootstrap-unlock-self", sys, "alter user " + boot + " unlock");
        login("bootstrap-unlocked", boot, original);
        for (Connection c : opened) {
            if (c != sys) c.close();
        }
        step("drop-a", sys, "drop account lk_a");
        step("drop-b", sys, "drop account lk_b");
        if (sys != null) sys.close();
    }
}
