import java.sql.Connection;

/** Exercises multi-privilege account GRANT/REVOKE on disposable instances. */
public class MixedAccountGrantProbe {
    static void step(String name, Connection connection, String sql) {
        OwnershipProbe.step(name, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account mixprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("mixprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role worker,recipient");
                step("actor", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("receiver", admin, "create user receiver identified by 'synthetic-user' default role recipient");
                step("victim", admin, "create user victim identified by 'synthetic-user'");
                try (Connection actor = OwnershipProbe.connect("mixprobe:actor:worker", "synthetic-user", "");
                     Connection receiver = OwnershipProbe.connect("mixprobe:receiver:recipient", "synthetic-user", "")) {
                    step("initial-denied", actor, "create user initial_user identified by 'synthetic-user'");
                    step("grant-three", admin, "grant connect, create user, drop user on account * to worker");
                    step("create-granted", actor, "create user candidate identified by 'synthetic-user'");
                    step("drop-granted", actor, "drop user candidate");
                    step("alter-denied", actor, "alter user victim identified by 'synthetic-new'");
                    step("grant-four", admin, "grant connect, create user, alter user, drop user on account * to worker");
                    step("alter-granted", actor, "alter user victim identified by 'synthetic-new'");
                    step("revoke-two", admin, "revoke create user, drop user on account * from worker");
                    step("create-revoked", actor, "create user revoked_user identified by 'synthetic-user'");
                    step("alter-retained", actor, "alter user victim identified by 'synthetic-user'");
                    step("grant-missing-role", admin, "grant create user, drop user on account * to worker,missing");
                    step("missing-role-atomic", actor, "create user atomic_user identified by 'synthetic-user'");
                    step("grant-banned", admin, "grant create user, create account on account * to worker");
                    step("banned-atomic", actor, "create user banned_user identified by 'synthetic-user'");
                    step("grant-wrong-object", admin, "grant create user, drop user on database * to worker");
                    step("grant-before-revoke", admin, "grant create user, drop user on account * to worker");
                    step("revoke-missing-role", admin, "revoke create user, drop user on account * from worker,missing");
                    step("revoke-missing-atomic", actor, "create user retained_user identified by 'synthetic-user'");
                    step("drop-retained", actor, "drop user retained_user");
                    step("revoke-if-exists", admin, "revoke if exists create user, drop user on account * from worker,missing");
                    step("if-exists-revoked", actor, "create user removed_user identified by 'synthetic-user'");
                    step("option-grant", admin, "grant create user, drop user on account * to worker with grant option");
                    step("option-delegate", actor, "grant create user, drop user on account * to recipient");
                    step("delegated-create", receiver, "create user delegated_user identified by 'synthetic-user'");
                    step("delegated-drop", receiver, "drop user delegated_user");
                    step("revoke-option-source", admin, "revoke create user, drop user on account * from worker");
                    step("delegated-after-revoke", receiver, "create user still_delegated identified by 'synthetic-user'");
                    step("drop-after-revoke", receiver, "drop user still_delegated");
                }
            }
            step("drop-account", sys, "drop account mixprobe");
        }
    }
}
