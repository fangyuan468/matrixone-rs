import java.sql.Connection;

/** Tests account-management delegation and role paths on disposable instances. */
public class AccountOptionProbe {
    static void step(String name, Connection connection, String sql) {
        OwnershipProbe.step(name, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("account", sys, "create account optprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("optprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role base,worker,recipient,leaf,srole");
                step("actor", admin, "create user actor identified by 'synthetic-user' default role worker");
                step("receiver", admin, "create user receiver identified by 'synthetic-user' default role recipient");
                step("leaf-user", admin, "create user leafuser identified by 'synthetic-user' default role leaf");
                try (Connection actor = OwnershipProbe.connect("optprobe:actor:worker", "synthetic-user", "");
                     Connection receiver = OwnershipProbe.connect("optprobe:receiver:recipient", "synthetic-user", "");
                     Connection leaf = OwnershipProbe.connect("optprobe:leafuser:leaf", "synthetic-user", "")) {
                    step("grant-base-option", admin, "grant create user on account * to base with grant option");
                    step("inherit-plain", admin, "grant base to worker");
                    step("inherit-use", actor, "create user inherited_user identified by 'synthetic-user'");
                    step("cleanup-inherited", admin, "drop user inherited_user");
                    step("inherit-plain-delegate", actor, "grant create user on account * to recipient");
                    step("inherit-option", admin, "grant base to worker with grant option");
                    step("inherit-option-delegate", actor, "grant create user on account * to recipient");
                    step("recipient-create", receiver, "create user recipient_user identified by 'synthetic-user'");
                    step("cleanup-recipient", admin, "drop user recipient_user");
                    step("recipient-no-option", receiver, "grant create user on account * to leaf");
                    step("grant-recipient-option", actor, "grant create user on account * to recipient with grant option");
                    step("recipient-delegates", receiver, "grant create user on account * to leaf");
                    step("leaf-create", leaf, "create user leaf_user identified by 'synthetic-user'");
                    step("cleanup-leaf", admin, "drop user leaf_user");
                    step("inherit-plain-again", admin, "grant base to worker");
                    step("inherit-option-removed", actor, "grant create user on account * to leaf");
                    step("direct-options", admin, "grant create user, drop user on account * to worker with grant option");
                    step("direct-delegate", actor, "grant create user, drop user on account * to recipient");
                    step("recipient-create-direct", receiver, "create user direct_user identified by 'synthetic-user'");
                    step("recipient-drop-direct", receiver, "drop user direct_user");
                    step("direct-no-option", admin, "grant create user on account * to worker");
                    step("direct-option-removed", actor, "grant create user on account * to leaf");
                    step("drop-option-retained", actor, "grant drop user on account * to leaf");
                    step("revoke-drop", admin, "revoke drop user on account * from worker");
                    step("drop-option-revoked", actor, "grant drop user on account * to leaf");
                    step("recipient-still-creates", receiver, "create user retained_user identified by 'synthetic-user'");
                    step("recipient-still-drops", receiver, "drop user retained_user");
                    step("secondary-member", admin, "grant srole to actor");
                    step("secondary-option", admin, "grant alter user on account * to srole with grant option");
                    step("secondary-disabled", actor, "grant alter user on account * to leaf");
                    step("secondary-enable", actor, "set secondary role all");
                    step("secondary-enabled", actor, "grant alter user on account * to leaf");
                    step("secondary-disable", actor, "set secondary role none");
                    step("secondary-disabled-again", actor, "grant alter user on account * to leaf");
                }
            }
            step("drop-account", sys, "drop account optprobe");
        }
    }
}
