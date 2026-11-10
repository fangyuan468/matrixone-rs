import java.sql.Connection;
import java.sql.SQLException;

public class RoleSwitchProbe {
    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account switch_a admin_name admin identified by 'synthetic-admin'");
            Connection admin = OwnershipProbe.connect("switch_a:admin", "synthetic-admin", "");
            step("create-roles", admin, "create role r1,r2,r3");
            step("create-user", admin, "create user u identified by 'synthetic-user'");
            step("grant-member", admin, "grant r1,r2 to u");
            step("grant-inherited", admin, "grant r3 to r1");
            step("grant-create", admin, "grant create database on account * to r2");
            Connection user = OwnershipProbe.connect("switch_a:u", "synthetic-user", "");
            step("public-create", user, "create database public_no");
            step("set-r1", user, "set role r1");
            step("r1-create", user, "create database r1_no");
            step("set-r3-inherited-only", user, "set role r3");
            step("set-missing", user, "set role missing");
            step("r1-after-failed-switch", user, "create database still_no");
            step("set-r2", user, "set role r2");
            step("r2-create", user, "create database r2_yes");
            step("set-public", user, "set role public");
            step("public-again-create", user, "create database public_again_no");
            step("secondary-all", user, "set secondary role all");
            step("all-create", user, "create database all_yes");
            step("secondary-none", user, "set secondary role none");
            step("none-create", user, "create database none_no");
            step("switch-r2-again", user, "set role r2");
            step("r2-drop-all-owned", user, "drop database all_yes");
            step("switch-r1-again", user, "set role r1");
            step("r1-drop-all-owned", user, "drop database all_yes");
            step("switch-r2-before-revoke", user, "set role r2");
            step("revoke-r2", admin, "revoke r2 from u");
            step("revoked-r2-create", user, "create database revoked_no");
            step("revoked-r2-switch", user, "set role r2");
            step("set-r1-after-revoke", user, "set role r1");
            step("r1-after-revoke", user, "create database r1_still_no");
            user.close();
            admin.close();
            step("drop-account", sys, "drop account switch_a");
        }
    }
}
