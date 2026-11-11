import java.sql.Connection;
import java.sql.SQLException;

/** Compares role administration and privilege delegation in disposable instances. */
public class ManageGrantsProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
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
            step("create-account", sys, "create account manageprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("manageprobe:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role manager, worker, target, inherited, allrole");
                step("create-actor", admin, "create user actor identified by 'synthetic-user' default role manager");
                step("create-victim", admin, "create user victim identified by 'synthetic-user' default role worker");
                step("create-all-user", admin, "create user alluser identified by 'synthetic-user' default role allrole");
                step("grant-bad-object", admin, "grant manage grants on database * to manager");
                try (Connection actor = connect("connect-actor", "manageprobe:actor:manager");
                     Connection alluser = connect("connect-all-user", "manageprobe:alluser:allrole")) {
                    step("role-before", actor, "grant target to victim");
                    step("grant-manage", admin, "grant manage grants on account * to manager");
                    step("role-grant", actor, "grant target to victim");
                    step("role-revoke", actor, "revoke target from victim");
                    step("role-grant-option", actor, "grant target to victim with grant option");
                    step("role-inherit", actor, "grant target to worker");
                    step("role-uninherit", actor, "revoke target from worker");
                    step("grant-user-privilege", actor, "grant create user on account * to worker");
                    step("revoke-user-privilege", actor, "revoke create user on account * from worker");
                    step("grant-table-privilege", actor, "grant create table on database * to worker");
                    step("grant-manage-again", actor, "grant manage grants on account * to worker");
                    step("create-user", actor, "create user added identified by 'synthetic-user'");
                    step("grant-create-user", admin, "grant create user on account * to manager");
                    step("create-with-role", actor, "create user added identified by 'synthetic-user' default role target");
                    step("grant-manage-option", admin, "grant manage grants on account * to manager with grant option");
                    step("delegate-manage-option", actor, "grant manage grants on account * to worker");
                    step("remove-grant-option", admin, "grant manage grants on account * to manager");
                    step("delegate-after-option-removed", actor, "grant manage grants on account * to worker");
                    step("admin-grant-all", admin, "grant all on account * to allrole");
                    step("all-create-role", alluser, "create role allmade");
                    step("all-create-user", alluser, "create user allmade_user identified by 'synthetic-user'");
                    step("all-create-db", alluser, "create database allmade");
                    step("all-grant-role", alluser, "grant target to victim");
                    step("all-revoke-role", alluser, "revoke target from victim");
                    step("all-grant-user-privilege", alluser, "grant create user on account * to worker");
                    step("all-revoke-user-privilege", alluser, "revoke create user on account * from worker");
                    step("all-grant-table-privilege", alluser, "grant create table on database * to worker");
                    step("all-grant-account", alluser, "grant create account on account * to worker");
                    step("revoke-manage", admin, "revoke manage grants on account * from manager");
                    step("role-after-revoke", actor, "grant target to victim");
                    step("create-without-manage", actor, "create user denied_user identified by 'synthetic-user' default role target");
                    step("grant-inherited-manage", admin, "grant manage grants on account * to inherited");
                    step("inherit-manager", admin, "grant inherited to manager");
                    step("role-after-inherit", actor, "grant target to victim");
                    step("grant-inherited-option", admin, "grant manage grants on account * to inherited with grant option");
                    step("delegate-inherited-no-option", actor, "grant manage grants on account * to worker");
                    step("inherit-with-option", admin, "grant inherited to manager with grant option");
                    step("delegate-inherited-option", actor, "grant manage grants on account * to worker");
                    step("uninherit-manager", admin, "revoke inherited from manager");
                    step("role-after-uninherit", actor, "revoke target from victim");
                    step("grant-secondary", admin, "grant inherited to actor");
                    step("role-secondary-disabled", actor, "revoke target from victim");
                    step("enable-secondary", actor, "set secondary role all");
                    step("role-secondary-enabled", actor, "revoke target from victim");
                    step("disable-secondary", actor, "set secondary role none");
                    step("revoke-all", admin, "revoke all on account * from allrole");
                    step("role-after-all-revoke", alluser, "grant target to victim");
                    step("create-after-all-revoke", alluser, "create role deniedrole");
                }
            }
            step("drop-account", sys, "drop account manageprobe");
        }
    }
}
