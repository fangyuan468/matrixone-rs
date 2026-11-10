import java.sql.Connection;
import java.sql.SQLException;

public class RoleGraphProbe {
    static Connection login(String label, String user) {
        try {
            Connection c = OwnershipProbe.connect(user, "synthetic-user", "");
            System.out.println(label + "\tOK");
            return c;
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
            return null;
        }
    }

    static void step(String label, Connection c, String sql) {
        if (c == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, c, sql);
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account graph_a admin_name admin identified by 'synthetic-admin'");
            step("create-other-account", sys, "create account graph_b admin_name admin identified by 'synthetic-admin'");
            Connection admin = OwnershipProbe.connect("graph_a:admin", "synthetic-admin", "");
            Connection other = OwnershipProbe.connect("graph_b:admin", "synthetic-admin", "");
            step("create-roles", admin, "create role r1,r2,r3");
            step("create-users", admin, "create user u identified by 'synthetic-user', v identified by 'synthetic-user', w identified by 'synthetic-user', x identified by 'synthetic-user'");
            step("grant-create", admin, "grant create database on account * to r1");
            step("grant-user", admin, "grant r3 to u");
            step("grant-object-owner", admin, "grant r1 to w");
            Connection owner = login("login-owner", "graph_a:w:r1");
            step("owner-database", owner, "create database graph_objects");
            step("owner-table", owner, "create table graph_objects.t (a int)");
            step("owner-drop-database", owner, "create database graph_drop");
            step("owner-insert", owner, "insert into graph_objects.t values (1)");
            Connection member = login("login-member", "graph_a:u:r3");
            step("before-inheritance", member, "create database before_inheritance");
            step("grant-edge-1", admin, "grant r1 to r2");
            step("grant-edge-2", admin, "grant r2 to r3");
            step("inherited-create", member, "create database inherited_create");
            step("inherited-use", member, "use graph_objects");
            step("inherited-select", member, "select * from graph_objects.t");
            step("inherited-insert", member, "insert into graph_objects.t values (2)");
            step("inherited-create-table", member, "create table graph_objects.newtable (a int)");
            step("inherited-drop-table", member, "drop table graph_objects.newtable");
            step("inherited-drop-database", member, "drop database graph_drop");
            Connection inheritedLogin = login("login-inherited-only", "graph_a:u:r1");
            step("indirect-cycle", admin, "grant r3 to r1");
            step("self-cycle", admin, "grant r1 to r1");
            step("revoke-edge", admin, "revoke r2 from r3");
            step("after-revoke", member, "create database after_revoke");
            step("object-after-revoke", member, "select * from graph_objects.t");
            step("regrant-edge", admin, "grant r2 to r3");
            step("after-regrant", member, "create database after_regrant");
            step("object-after-regrant", member, "select * from graph_objects.t");
            step("batch-missing-user", admin, "grant r1,r2 to x,missing");
            Connection missingUserRollback = login("missing-user-rollback", "graph_a:x:r1");
            step("batch-missing-role", admin, "grant r1,missing to x,v");
            Connection missingRoleRollback = login("missing-role-rollback", "graph_a:x:r1");
            step("batch-grant", admin, "grant r1,r2 to u,v,v");
            Connection batchU = login("batch-login-u", "graph_a:u:r1");
            Connection batchV = login("batch-login-v", "graph_a:v:r2");
            step("batch-revoke", admin, "revoke r1,r2 from u,v,v");
            Connection revokedU = login("batch-revoked-u", "graph_a:u:r1");
            Connection revokedV = login("batch-revoked-v", "graph_a:v:r2");
            step("other-roles", other, "create role r1,r2,r3");
            step("other-users", other, "create user u identified by 'synthetic-user'");
            step("other-grant", other, "grant r3 to u");
            Connection otherUser = login("other-login", "graph_b:u:r3");
            step("other-inheritance", otherUser, "create database other_should_deny");
            step("drop-middle", admin, "drop role r2");
            step("after-drop-middle", member, "create database after_drop_middle");
            step("recreate-middle", admin, "create role r2");
            step("after-recreate-middle", member, "create database after_recreate_middle");
            for (Connection c : new Connection[]{member, owner, inheritedLogin, missingUserRollback,
                    missingRoleRollback, batchU, batchV, revokedU, revokedV, otherUser, admin, other}) {
                if (c != null) c.close();
            }
            step("drop-account", sys, "drop account graph_a");
            step("drop-other-account", sys, "drop account graph_b");
        }
    }
}
