import java.sql.Connection;
import java.sql.SQLException;

public class DisplayGrantProbe {
    static void step(String label, Connection connection, String sql) {
        if (connection == null) System.out.println(label + "\tNOT_EXECUTED");
        else OwnershipProbe.step(label, connection, sql);
    }

    static void connect(String label, String user, String database) {
        try (Connection ignored = OwnershipProbe.connect(user, "synthetic-user", database)) {
            System.out.println(label + "\tOK");
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
        }
    }

    public static void main(String[] args) throws Exception {
        OwnershipProbe.port = args[0];
        try (Connection sys = OwnershipProbe.connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account display_a admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = OwnershipProbe.connect("display_a:admin", "synthetic-admin", "")) {
                step("create-roles", admin, "create role r1,r2,base");
                step("create-user", admin, "create user u identified by 'synthetic-user' default role r1");
                step("create-public-user", admin, "create user p identified by 'synthetic-user'");
                step("create-db1", admin, "create database db1");
                step("create-db2", admin, "create database db2");
                step("create-table1", admin, "create table db1.t1 (a int)");
                step("create-table2", admin, "create table db2.t2 (a int)");
                try (Connection user = OwnershipProbe.connect("display_a:u:r1", "synthetic-user", "");
                     Connection publicUser = OwnershipProbe.connect("display_a:p", "synthetic-user", "")) {
                    step("show-databases-before", user, "show databases");
                    step("use-before", user, "use db1");
                    step("all-before-connect", user, "set secondary role all");
                    step("all-public-connect", user, "use db1");
                    step("none-before-connect", user, "set secondary role none");
                    step("none-no-connect", user, "use db2");
                    step("show-tables-before", user, "show tables");
                    step("public-use-before", publicUser, "use db1");
                    step("public-show-before", publicUser, "show databases");
                    connect("initial-db-before", "display_a:u:r1", "db1");
                    step("grant-show-db", admin, "grant show databases on account * to r1");
                    step("show-databases-after", user, "show databases");
                    step("use-after-show-db", user, "use db1");
                    step("bad-show-db-scope", admin, "grant show databases on database * to r1");
                    step("grant-show-table-db1", admin, "grant show tables on database db1 to r1");
                    step("use-before-connect", user, "use db1");
                    step("grant-connect", admin, "grant connect on account * to r1");
                    step("use-after-connect", user, "use db1");
                    connect("initial-db-after", "display_a:u:r1", "db1");
                    step("show-db1-after-grant", user, "show tables");
                    step("use-db2", user, "use db2");
                    step("show-db2-before-grant", user, "show tables");
                    step("grant-show-table-star", admin, "grant show tables on database * to r1");
                    step("show-db2-after-star", user, "show tables");
                    step("grant-create-table-star", admin, "grant create table on database * to r1");
                    step("grant-show-table-alt-star", admin, "grant show tables on database *.* to r1");
                    step("revoke-show-table-alt-star", admin, "revoke show tables on database *.* from r1");
                    step("show-db2-after-alt-revoke", user, "show tables");
                    step("revoke-create-table-star", admin, "revoke create table on database * from r1");
                    step("show-db2-after-other-revoke", user, "show tables");
                    step("revoke-show-table-star", admin, "revoke show tables on database * from r1");
                    step("show-db2-after-revoke", user, "show tables");
                    step("use-db1-again", user, "use db1");
                    step("show-db1-scoped", user, "show tables");
                    step("revoke-show-table-db1", admin, "revoke show tables on database db1 from r1");
                    step("show-db1-after-revoke", user, "show tables");
                    step("revoke-show-db", admin, "revoke show databases on account * from r1");
                    step("show-db-after-revoke", user, "show databases");
                    step("revoke-connect", admin, "revoke connect on account * from r1");
                    step("use-after-revoke", user, "use db2");
                    step("grant-base-connect", admin, "grant connect on account * to base");
                    step("grant-base-show-db", admin, "grant show databases on account * to base");
                    step("grant-base-show-table", admin, "grant show tables on database db1 to base");
                    step("inherit-base", admin, "grant base to r1");
                    step("inherited-use", user, "use db1");
                    step("inherited-show-db", user, "show databases");
                    step("inherited-show-table", user, "show tables");
                    step("revoke-base", admin, "revoke base from r1");
                    step("use-after-inheritance-revoke", user, "use db2");
                    step("grant-r2-connect", admin, "grant connect on account * to r2");
                    step("grant-r2-to-user", admin, "grant r2 to u");
                    step("set-secondary", user, "set secondary role all");
                    step("secondary-use", user, "use db2");
                    step("set-secondary-none", user, "set secondary role none");
                    step("none-use", user, "use db1");
                    step("revoke-public-connect", admin, "revoke connect on account * from public");
                }
            }
            step("drop-account", sys, "drop account display_a");
        }
    }
}
