import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;

/** Tests the boundaries of account ALL using disposable instances and synthetic principals. */
public class AccountAllProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) {
            System.out.println(label + "\tNOT_EXECUTED");
            return;
        }
        try (Statement statement = connection.createStatement()) {
            statement.execute(sql);
            System.out.println(label + "\tOK");
        } catch (SQLException error) {
            System.out.println(label + "\tERROR " + error.getErrorCode() + " " + error.getSQLState());
        }
    }

    static Connection connect(String label, String user) {
        try {
            Connection connection = OwnershipProbe.connect(user, "synthetic-user", "");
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
            step("create-account", sys, "create account allprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("allprobe:admin", "synthetic-admin", "")) {
                step("roles", admin, "create role allrole,base,target,nextrole,recipient");
                step("actor", admin, "create user actor identified by 'synthetic-user' default role allrole");
                step("next-user", admin, "create user nextuser identified by 'synthetic-user' default role nextrole");
                step("victim", admin, "create user victim identified by 'synthetic-user' default role recipient");
                step("secure-db", admin, "create database securedb");
                step("drop-db", admin, "create database dropdb");
                step("secure-table", admin, "create table securedb.t (id int)");
                try (Connection actor = connect("connect-actor", "allprobe:actor:allrole");
                     Connection next = connect("connect-next", "allprobe:nextuser:nextrole")) {
                    step("before-create-role", actor, "create role denied_before");
                    step("grant-all", admin, "grant all on account * to allrole");
                    step("create-role", actor, "create role created_role");
                    step("alter-role", actor, "alter role created_role rename to renamed_role");
                    step("drop-role", actor, "drop role renamed_role");
                    step("create-user", actor, "create user created_user identified by 'synthetic-user'");
                    step("create-user-default", actor, "create user default_user identified by 'synthetic-user' default role target");
                    step("alter-user", actor, "alter user created_user identified by 'synthetic-new'");
                    step("drop-user", actor, "drop user created_user");
                    step("create-db", actor, "create database actordb");
                    step("drop-other-db", actor, "drop database dropdb");
                    step("show-databases", actor, "show databases");
                    step("use-other-db", actor, "use securedb");
                    step("show-other-tables", actor, "show tables");
                    step("create-other-table", actor, "create table securedb.denied_t (id int)");
                    step("read-other-table", actor, "select count(*) from securedb.t");
                    step("grant-role", actor, "grant target to victim");
                    step("revoke-role", actor, "revoke target from victim");
                    step("grant-user-without-option", actor, "grant create user on account * to recipient");
                    step("grant-manage-without-option", actor, "grant manage grants on account * to recipient");
                    step("grant-all-without-option", actor, "grant all on account * to nextrole");
                    step("grant-all-option", admin, "grant all on account * to allrole with grant option");
                    step("grant-all-remove-option", admin, "grant all on account * to allrole");
                    step("delegate-after-option-removed", actor, "grant all on account * to recipient");
                    step("grant-all-option-again", admin, "grant all on account * to allrole with grant option");
                    step("grant-create-user", actor, "grant create user on account * to recipient");
                    step("grant-drop-db", actor, "grant drop database on account * to recipient");
                    step("grant-manage", actor, "grant manage grants on account * to recipient");
                    step("grant-all-option-to-next", actor, "grant all on account * to nextrole with grant option");
                    step("grant-create-table", actor, "grant create table on database * to recipient");
                    step("revoke-user", actor, "revoke create user on account * from recipient");
                    step("grant-create-account", actor, "grant create account on account * to recipient");
                    step("next-create-role", next, "create role next_role");
                    step("next-grant-all", next, "grant all on account * to recipient");
                    step("grant-individual", admin, "grant create user on account * to allrole");
                    step("revoke-individual", admin, "revoke create user on account * from allrole");
                    step("user-after-individual-revoke", actor, "create user still_all identified by 'synthetic-user'");
                    step("regrant-individual", admin, "grant create user on account * to allrole");
                    step("revoke-all", admin, "revoke all on account * from allrole");
                    step("role-after-revoke", actor, "create role denied_after");
                    step("user-after-all-revoke", actor, "create user individual_user identified by 'synthetic-user'");
                    step("next-after-source-revoke", next, "create role next_after");
                    step("revoke-individual-final", admin, "revoke create user on account * from allrole");
                    step("user-after-both-revoked", actor, "create user denied_user identified by 'synthetic-user'");
                    step("grant-base-option", admin, "grant all on account * to base with grant option");
                    step("inherit-base", admin, "grant base to allrole");
                    step("role-after-inherit", actor, "create role inherited_role");
                    step("all-delegate-inherit-no-option", actor, "grant all on account * to recipient");
                    step("inherit-base-option", admin, "grant base to allrole with grant option");
                    step("all-delegate-inherit-option", actor, "grant all on account * to recipient");
                    step("uninherit-base", admin, "revoke base from allrole");
                    step("role-after-uninherit", actor, "create role denied_uninherit");
                    step("grant-secondary", admin, "grant base to actor");
                    step("secondary-disabled", actor, "create role denied_secondary");
                    step("enable-secondary", actor, "set secondary role all");
                    step("secondary-enabled", actor, "create role enabled_secondary");
                    step("secondary-grant", actor, "grant all on account * to recipient");
                    step("disable-secondary", actor, "set secondary role none");
                }
            }
            step("drop-account", sys, "drop account allprobe");
        }
    }
}
