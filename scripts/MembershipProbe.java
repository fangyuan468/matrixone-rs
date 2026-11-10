import java.sql.Connection;
import java.sql.SQLException;

public class MembershipProbe {
    static Connection login(String label, String user, String password) {
        try {
            Connection c = OwnershipProbe.connect(user, password, "");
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
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account mprobe admin_name admin identified by 'synthetic-admin'");
            Connection admin = login("account-login", "mprobe:admin", "synthetic-admin");
            step("create-roles", admin, "create role member_r,member_x");
            step("grant-create-db-r", admin, "grant create database on account * to member_r");
            step("grant-create-db-x", admin, "grant create database on account * to member_x");
            step("create-implicit-user", admin, "create user member_u identified by 'synthetic-user'");
            step("create-if-not-exists", admin, "create user if not exists member_u identified by 'another-synthetic'");
            Connection defaultUser = login("login-implicit", "mprobe:member_u", "synthetic-user");
            Connection publicUser = login("login-public", "mprobe:member_u:public", "synthetic-user");
            Connection absent = login("login-before-grant", "mprobe:member_u:member_r", "synthetic-user");
            step("public-create-db", publicUser, "create database should_deny");
            step("grant-role", admin, "grant member_r to member_u");
            Connection member = login("login-granted-role", "mprobe:member_u:member_r", "synthetic-user");
            step("member-create-db", member, "create database member_db");
            step("default-after-grant", defaultUser, "create database should_still_deny");
            step("revoke-role", admin, "revoke member_r from member_u");
            step("existing-after-revoke", member, "create database revoked_db");
            Connection revoked = login("login-after-revoke", "mprobe:member_u:member_r", "synthetic-user");
            step("regrant-role", admin, "grant member_r to member_u");
            step("existing-after-regrant", member, "create database regranted_db");
            step("drop-role", admin, "drop role member_r");
            step("recreate-role", admin, "create role member_r");
            Connection recreated = login("login-after-role-recreate", "mprobe:member_u:member_r", "synthetic-user");
            step("grant-recreated-role", admin, "grant member_r to member_u");
            Connection regrantedRecreated = login("login-after-recreated-grant", "mprobe:member_u:member_r", "synthetic-user");
            step("recreated-role-create-db", regrantedRecreated, "create database recreated_without_privilege");
            step("create-explicit-user", admin, "create user member_v identified by 'synthetic-user' default role member_x");
            Connection explicit = login("login-explicit-default", "mprobe:member_v", "synthetic-user");
            Connection implicitPublic = login("explicit-user-login-public", "mprobe:member_v:public", "synthetic-user");
            step("explicit-default-create-db", explicit, "create database explicit_db");
            step("explicit-public-create-db", implicitPublic, "create database public_db");
            step("revoke-default-role", admin, "revoke member_x from member_v");
            step("existing-default-after-revoke", explicit, "create database revoked_default_db");
            Connection revokedDefault = login("login-default-after-revoke", "mprobe:member_v", "synthetic-user");
            step("query-default-after-revoke", revokedDefault, "select current_role()");
            step("create-default-after-revoke", revokedDefault, "create database should_deny_revoked_default");
            Connection explicitlyRevokedDefault = login("login-explicit-default-after-revoke", "mprobe:member_v:member_x", "synthetic-user");
            Connection publicAfterRevoke = login("login-public-after-default-revoke", "mprobe:member_v:public", "synthetic-user");
            step("regrant-default-role", admin, "grant member_x to member_v");
            step("existing-default-after-regrant", explicit, "create database regranted_default_db");
            for (Connection c : new Connection[]{defaultUser, publicUser, absent, member, revoked, recreated, regrantedRecreated, explicit, implicitPublic, revokedDefault, explicitlyRevokedDefault, publicAfterRevoke, admin}) {
                if (c != null) c.close();
            }
            step("drop-account", sys, "drop account mprobe");
        }
    }
}
