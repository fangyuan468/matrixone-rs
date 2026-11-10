import java.sql.Connection;
import java.sql.SQLException;

public class SystemRoleProbe {
    static Connection login(String label, String user) {
        try {
            Connection c = OwnershipProbe.connect(user, "synthetic-user", "");
            System.out.println(label + "\tOK");
            return c;
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
            return null;
        }
    }

    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection admin = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("drop-missing-role", admin, "drop role if exists sysp_r");
            step("create-role", admin, "create role sysp_r");
            step("drop-missing-user", admin, "drop user if exists sysp_u");
            step("create-user", admin, "create user sysp_u identified by 'synthetic-user' default role sysp_r");
            Connection old = login("login", "sys:sysp_u:sysp_r");
            step("select-constant", old, "select 1");
            step("unprivileged-create-account", old, "create account sysp_forbidden admin_name a identified by 'synthetic'");
            step("unprivileged-create-role", old, "create role sysp_forbidden");
            step("unprivileged-create-db", old, "create database sysp_db");
            step("grant-create-db", admin, "grant create database on account * to sysp_r");
            step("create-owned-db", old, "create database sysp_db");
            step("create-owned-table", old, "create table sysp_db.t (id int)");
            step("insert-owned", old, "insert into sysp_db.t values (42)");
            step("select-owned", old, "select id from sysp_db.t");
            step("drop-user", admin, "drop user sysp_u");
            step("old-session-after-drop-user", old, "select 1");
            try (Connection deleted = login("login-after-drop-user", "sys:sysp_u:sysp_r")) { }
            step("recreate-user", admin, "create user sysp_u identified by 'synthetic-user' default role sysp_r");
            step("old-session-after-recreate-user", old, "select 1");
            Connection current = login("login-recreated-user", "sys:sysp_u:sysp_r");
            step("recreated-user-select-owned", current, "select id from sysp_db.t");
            step("drop-role-with-user-and-owned-objects", admin, "drop role sysp_r");
            step("existing-session-after-drop-role", current, "select id from sysp_db.t");
            try (Connection droppedRole = login("login-after-drop-role", "sys:sysp_u:sysp_r")) { }
            step("recreate-role", admin, "create role sysp_r");
            try (Connection recreatedRole = login("login-after-recreate-role", "sys:sysp_u:sysp_r")) { }
            step("cleanup-user", admin, "drop user if exists sysp_u");
            step("cleanup-role", admin, "drop role if exists sysp_r");
            step("cleanup-db", admin, "drop database if exists sysp_db");
            if (old != null) old.close();
            if (current != null) current.close();
        }
    }
}
