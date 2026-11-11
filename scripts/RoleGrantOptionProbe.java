import java.sql.Connection;

/** Synthetic role delegation experiment against disposable instances. */
public class RoleGrantOptionProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account mrgrant_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("mrgrant_a:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role ractive,rmid,rsource,rdest,rsink,rsink2,rdirect,rother");
                step("create-actor", admin, "create user actor identified by 'synthetic-actor' default role ractive");
                step("create-receiver", admin, "create user receiver identified by 'synthetic-receiver' default role rdest");
                step("grant-rmid-option", admin, "grant rmid to ractive with grant option");
                step("grant-rsource-plain", admin, "grant rsource to rmid");
                try (Connection actor = OwnershipProbe.connect("mrgrant_a:actor:ractive", "synthetic-actor", "");
                     Connection receiver = OwnershipProbe.connect("mrgrant_a:receiver:rdest", "synthetic-receiver", "")) {
                    step("chain-with-plain-edge", actor, "grant rsource to rdest");
                    step("grant-rsource-option", admin, "grant rsource to rmid with grant option");
                    step("chain-with-options", actor, "grant rsource to rdest with grant option");
                    step("receiver-regrants", receiver, "grant rsource to rsink with grant option");
                    step("receiver-revokes", receiver, "revoke rsource from rsink");
                    step("receiver-regrants-again", receiver, "grant rsource to rsink with grant option");
                    step("revoke-upstream", admin, "revoke rsource from rmid");
                    step("actor-regrant-after-revoke", actor, "grant rsource to rother");
                    step("receiver-regrant-after-upstream-revoke", receiver, "grant rsource to rsink2");
                    step("downgrade-rdest", admin, "grant rsource to rdest");
                    step("receiver-regrant-after-downgrade", receiver, "grant rsource to rother");
                    step("rdirect-option", admin, "grant rdirect to actor with grant option");
                    step("rdirect-disabled", actor, "grant rdirect to rother");
                    step("secondary-all", actor, "set secondary role all");
                    step("rdirect-enabled", actor, "grant rdirect to rother with grant option");
                    step("rdirect-downgrade", admin, "grant rdirect to actor");
                    step("rdirect-after-downgrade", actor, "grant rdirect to rsink");
                    step("primary-option", admin, "grant ractive to actor with grant option");
                    step("primary-regrant", actor, "grant ractive to rother");
                    step("primary-downgrade", admin, "grant ractive to actor");
                    step("primary-after-downgrade", actor, "grant ractive to rsink");
                    step("clear-plain-middle", admin, "grant rmid to ractive");
                    step("restore-rsource-option", admin, "grant rsource to rmid with grant option");
                    step("chain-with-plain-middle", actor, "grant rsource to rother");
                }
            }
            step("drop-account", sys, "drop account mrgrant_a");
        }
    }
}
