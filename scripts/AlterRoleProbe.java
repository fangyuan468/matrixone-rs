import java.sql.Connection;
import java.sql.SQLException;

/** Disposable differential experiment; original MO cases remain the acceptance test. */
public class AlterRoleProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    static Connection connect(String label, String user, String password) {
        try {
            Connection connection = OwnershipProbe.connect(user, password, "");
            System.out.println(label + "\tOK");
            return connection;
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState());
            return null;
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account alterprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("alterprobe:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role worker,base,target,other");
                step("create-actor", admin, "create user actor identified by 'synthetic-actor' default role worker");
                step("create-victim", admin, "create user victim identified by 'synthetic-victim' default role target");
                step("create-observer", admin, "create user observer identified by 'synthetic-observer' default role other");
                step("grant-victim", admin, "grant create database on account * to target");
                step("inherit-target", admin, "grant target to other");
                try (Connection actor = connect("connect-actor", "alterprobe:actor:worker", "synthetic-actor");
                     Connection victim = connect("connect-victim", "alterprobe:victim:target", "synthetic-victim");
                     Connection observer = connect("connect-observer", "alterprobe:observer:other", "synthetic-observer")) {
                    step("victim-before", victim, "create database before_rename");
                    step("alter-before-grant", actor, "alter role target rename to renamed");
                    step("grant-wrong-object", admin, "grant alter role on database * to worker");
                    step("grant-actor", admin, "grant alter role on account * to worker");
                    step("alter-after-grant", actor, "alter role target rename to renamed");
                    step("victim-existing-session", victim, "create database after_rename");
                    step("observer-inherited", observer, "create database inherited_after_rename");
                    try (Connection old = connect("connect-old-role", "alterprobe:victim:target", "synthetic-victim");
                         Connection renamed = connect("connect-new-role", "alterprobe:victim:renamed", "synthetic-victim");
                         Connection defaultRole = connect("connect-default-role", "alterprobe:victim", "synthetic-victim")) {
                        step("renamed-privilege", renamed, "create database via_renamed");
                        step("default-privilege", defaultRole, "create database via_default");
                    }
                    step("reuse-old-role", admin, "create role target");
                    step("grant-reused-role", admin, "grant create user on account * to target");
                    step("old-session-new-role-privilege", victim, "create user unauthorized identified by 'synthetic-new'");
                    step("revoke-renamed-privilege", admin, "revoke create database on account * from renamed");
                    step("victim-after-revoke", victim, "create database rejected_after_revoke");
                    step("observer-after-revoke", observer, "create database inherited_rejected");
                    step("regrant-renamed-privilege", admin, "grant create database on account * to renamed");
                    step("victim-after-regrant", victim, "create database accepted_after_regrant");
                    step("observer-after-regrant", observer, "create database inherited_accepted");
                    step("drop-reused-role", admin, "drop role target");
                    step("revoke-actor", admin, "revoke alter role on account * from worker");
                    step("alter-after-revoke", actor, "alter role renamed rename to target");
                    step("grant-base", admin, "grant alter role on account * to base");
                    step("inherit-base", admin, "grant base to worker");
                    step("alter-after-inherit", actor, "alter role renamed rename to target");
                    step("remove-base", admin, "revoke base from worker");
                    step("alter-after-uninherit", actor, "alter role target rename to renamed");
                    step("same-name", admin, "alter role target rename to target");
                    step("missing", admin, "alter role missing rename to renamed");
                    step("missing-if-exists", admin, "alter role if exists missing rename to renamed");
                    step("reserved-old", admin, "alter role public rename to renamed");
                    step("reserved-new", admin, "alter role target rename to public");
                    step("existing-role", admin, "alter role target rename to other");
                    step("existing-user", admin, "alter role target rename to actor");
                }
            }
            step("drop-account", sys, "drop account alterprobe");
        }
    }
}
