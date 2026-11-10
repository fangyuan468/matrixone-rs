import java.sql.Connection;

public class BatchUserProbe {
    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection admin = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            String[][] cases = {
                {"create-role", "create role bu_role"},
                {"grant-create", "grant create database on account * to bu_role"},
                {"batch-create", "create user bu_a identified by 'synthetic-a', bu_b identified by 'synthetic-b' default role bu_role"},
                {"create-existing", "create user bu_existing identified by 'synthetic'"},
                {"create-existing-in-batch", "create user bu_new identified by 'synthetic', bu_existing identified by 'synthetic'"},
                {"create-rollback-check", "create user bu_new identified by 'synthetic'"},
                {"drop-new", "drop user bu_new"},
                {"create-duplicate", "create user bu_new identified by 'synthetic', bu_new identified by 'synthetic'"},
                {"duplicate-rollback-check", "create user bu_new identified by 'synthetic'"},
                {"drop-new-again", "drop user bu_new"},
                {"create-if-not-exists", "create user if not exists bu_existing identified by 'synthetic', bu_new identified by 'synthetic' default role bu_role"},
                {"missing-default-even-if-exists", "create user if not exists bu_existing identified by 'synthetic' default role bu_missing"},
                {"role-name-if-not-exists", "create user if not exists bu_role identified by 'synthetic', bu_more identified by 'synthetic'"},
                {"role-name-skip-check", "create user bu_more identified by 'synthetic'"},
                {"drop-missing-in-batch", "drop user bu_a,bu_missing"},
                {"drop-rollback-check", "create user bu_a identified by 'synthetic'"},
                {"drop-duplicate-in-batch", "drop user bu_b,bu_b"},
                {"drop-duplicate-rollback-check", "create user bu_b identified by 'synthetic'"},
                {"batch-drop", "drop user bu_a,bu_b,bu_new,bu_more,bu_existing"},
                {"batch-drop-check", "create user bu_a identified by 'synthetic'"},
                {"drop-if-exists", "drop user if exists bu_a,bu_missing,bu_a"},
                {"cleanup-role", "drop role bu_role"},
            };
            for (String[] test : cases) OwnershipProbe.step(test[0], admin, test[1]);
        }
    }
}
