import java.sql.Connection;
import java.sql.SQLException;

/** Synthetic, disposable comparison; the original MO cases remain the acceptance test. */
public class AccountManagementProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    static void connect(String label, String user, String password) {
        try (Connection ignored = OwnershipProbe.connect(user, password, "")) {
            System.out.println(label + "\tOK");
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState());
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account mgrant_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("mgrant_a:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role worker,base,other");
                step("create-actor", admin, "create user actor identified by 'synthetic-actor' default role worker");
                try (Connection actor = OwnershipProbe.connect("mgrant_a:actor:worker", "synthetic-actor", "")) {
                    step("create-before", actor, "create user first identified by 'synthetic-first'");
                    step("grant-create-wrong-object", admin, "grant create user on database * to worker");
                    step("grant-show-wrong-object", admin, "grant show databases on database * to worker");
                    step("grant-create-account", admin, "grant create account on account * to worker");
                    step("grant-drop-account", admin, "grant drop account on account * to worker");
                    step("grant-alter-account", admin, "grant alter account on account * to worker");
                    step("revoke-create-account", admin, "revoke if exists create account on account * from worker");
                    step("grant-create-user", admin, "grant create user on account * to worker");
                    step("create-after", actor, "create user first identified by 'synthetic-first'");
                    step("drop-with-create-only", actor, "drop user first");
                    step("alter-with-create-only", actor, "alter user first identified by 'synthetic-new'");
                    step("grant-alter-user", admin, "grant alter user on account * to worker");
                    step("alter-after", actor, "alter user first identified by 'synthetic-new'");
                    connect("old-password", "mgrant_a:first", "synthetic-first");
                    connect("new-password", "mgrant_a:first", "synthetic-new");
                    step("revoke-alter", admin, "revoke if exists alter user on account * from worker");
                    step("alter-after-revoke", actor, "alter user first identified by 'synthetic-first'");
                    step("grant-drop-user", admin, "grant drop user on account * to worker");
                    step("drop-after", actor, "drop user first");
                    step("revoke-drop", admin, "revoke if exists drop user on account * from worker");
                    step("drop-after-revoke", actor, "drop user actor");
                    step("revoke-create", admin, "revoke if exists create user on account * from worker,missing");
                    step("create-after-revoke", actor, "create user second identified by 'synthetic-second'");
                    step("grant-create-base", admin, "grant create user on account * to base");
                    step("inherit-base", admin, "grant base to worker");
                    step("create-inherited", actor, "create user second identified by 'synthetic-second'");
                    step("uninherit-base", admin, "revoke base from worker");
                    step("create-after-uninherit", actor, "create user third identified by 'synthetic-third'");
                    step("grant-create-role", admin, "grant create role on account * to worker");
                    step("create-role", actor, "create role newrole");
                    step("drop-role-before", actor, "drop role newrole");
                    step("grant-drop-role", admin, "grant drop role on account * to worker");
                    step("drop-role-after", actor, "drop role newrole");
                    step("revoke-drop-role", admin, "revoke if exists drop role on account * from worker");
                    step("drop-role-revoked", actor, "drop role other");
                    step("grant-alter-admin", admin, "grant alter user on account * to worker");
                    step("alter-admin", actor, "alter user admin identified by 'synthetic-new'");
                }
            }
            step("drop-account", sys, "drop account mgrant_a");
        }
    }
}
