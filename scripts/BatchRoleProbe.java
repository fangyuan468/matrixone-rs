import java.sql.Connection;

public class BatchRoleProbe {
    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection admin = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            String[][] cases = {
                {"initial-cleanup", "drop role if exists sysp_a,sysp_b,sysp_c,sysp_d"},
                {"create-batch", "create role sysp_a,sysp_b,sysp_c"},
                {"create-existing-in-batch", "create role sysp_d,sysp_a"},
                {"create-rollback-check", "create role sysp_d"},
                {"drop-d", "drop role sysp_d"},
                {"create-duplicate-in-batch", "create role sysp_d,sysp_d"},
                {"duplicate-rollback-check", "create role sysp_d"},
                {"drop-d-again", "drop role sysp_d"},
                {"create-if-not-exists", "create role if not exists sysp_a,sysp_d"},
                {"if-not-exists-check", "create role sysp_d"},
                {"drop-missing-in-batch", "drop role sysp_b,sysp_missing"},
                {"drop-rollback-check", "create role sysp_b"},
                {"drop-if-exists", "drop role if exists sysp_b,sysp_missing"},
                {"drop-if-exists-check", "create role sysp_b"},
                {"drop-duplicate-in-batch", "drop role sysp_c,sysp_c"},
                {"drop-duplicate-rollback-check", "create role sysp_c"},
                {"drop-duplicate-if-exists", "drop role if exists sysp_c,sysp_c"},
                {"create-reserved-in-batch", "create role sysp_c,public"},
                {"reserved-rollback-check", "create role sysp_c"},
                {"create-user", "create user sysp_user identified by 'synthetic' default role sysp_a"},
                {"create-role-colliding-user", "create role sysp_e,sysp_user"},
                {"colliding-user-rollback-check", "create role sysp_e"},
                {"drop-e", "drop role sysp_e"},
                {"create-if-not-exists-collisions", "create role if not exists sysp_user,public,sysp_e"},
                {"if-not-exists-created-e", "create role sysp_e"},
                {"create-user-colliding-role", "create user sysp_a identified by 'synthetic' default role sysp_a"},
                {"cleanup-user", "drop user if exists sysp_user"},
                {"cleanup", "drop role if exists sysp_a,sysp_b,sysp_c,sysp_d,sysp_e"},
            };
            for (String[] test : cases) {
                OwnershipProbe.step(test[0], admin, test[1]);
            }
        }
    }
}
