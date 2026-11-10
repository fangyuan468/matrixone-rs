import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Properties;

public class OwnershipProbe {
    static String port;
    static Connection connect(String user, String password, String database) throws SQLException {
        Properties p = new Properties();
        p.setProperty("user", user);
        p.setProperty("password", password);
        p.setProperty("connectTimeout", "3000");
        p.setProperty("socketTimeout", "5000");
        p.setProperty("useSSL", "false");
        p.setProperty("useServerPrepStmts", "true");
        return DriverManager.getConnection("jdbc:mysql://127.0.0.1:" + port + "/" + database, p);
    }
    static void step(String label, Connection c, String sql) {
        try (Statement s = c.createStatement()) {
            String value = "OK";
            if (s.execute(sql)) {
                try (ResultSet rows = s.getResultSet()) {
                    value = rows.next() ? String.valueOf(rows.getString(1)) : "EMPTY";
                }
            }
            System.out.println(label + "\t" + value);
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
        }
    }
    public static void main(String[] args) throws Exception {
        port = args[0];
        try (Connection sys = connect(args[1], System.getenv("PROBE_PASSWORD"), "")) {
            step("create-account", sys, "create account ownerprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = connect("ownerprobe:admin", "synthetic-admin", "")) {
                step("role-a", admin, "create role ra");
                step("role-b", admin, "create role rb");
                step("grant-a", admin, "grant create database on account * to ra");
                step("grant-b", admin, "grant create database on account * to rb");
                step("user-a", admin, "create user ua identified by 'synthetic-user' default role ra");
                step("user-peer", admin, "create user peer identified by 'synthetic-user' default role ra");
                step("user-b", admin, "create user ub identified by 'synthetic-user' default role rb");
                step("admin-database", admin, "create database admindb");
                try (Connection a = connect("ownerprobe:ua:ra", "synthetic-user", "");
                     Connection peer = connect("ownerprobe:peer:ra", "synthetic-user", "");
                     Connection b = connect("ownerprobe:ub:rb", "synthetic-user", "")) {
                    step("create-owned-database", a, "create database own_db");
                    step("use-owned", a, "use own_db");
                    step("create-owned-table", a, "create table own_db.t (id int)");
                    step("insert-owned", a, "insert into own_db.t values (42)");
                    step("select-owned", a, "select id from own_db.t");
                    step("same-role-select", peer, "select id from own_db.t");
                    step("same-role-create", peer, "create table own_db.peer_t (id int)");
                    step("other-role-select", b, "select id from own_db.t");
                    step("other-role-create", b, "create table own_db.denied_t (id int)");
                    step("admin-create-table", admin, "create table own_db.admin_t (id int)");
                    step("admin-insert", admin, "insert into own_db.admin_t values (7)");
                    step("db-owner-read-admin-table", a, "select id from own_db.admin_t");
                    step("if-not-exists-admin-table", a, "create table if not exists own_db.admin_t (id int)");
                    step("read-admin-table-after-if-not-exists", a, "select id from own_db.admin_t");
                    step("if-not-exists-admin-db", a, "create database if not exists admindb");
                    step("create-in-admin-db", a, "create table admindb.denied_t (id int)");
                    step("admin-drop-owned-table", admin, "drop table own_db.t");
                    step("admin-recreate-table", admin, "create table own_db.t (id int)");
                    step("read-recreated-table", a, "select id from own_db.t");
                    step("revoke-create-db", admin, "revoke create database on account * from ra");
                    step("create-table-after-revoke", a, "create table own_db.after_revoke (id int)");
                    step("create-db-after-revoke", a, "create database denied_db");
                    step("drop-admin-table-as-db-owner", a, "drop table own_db.admin_t");
                    step("drop-owned-database", a, "drop database own_db");
                    try (Connection initial = connect("ownerprobe:peer:ra", "synthetic-user", "admindb")) {
                        System.out.println("initial-unowned-database\tOK");
                    } catch (SQLException e) {
                        System.out.println("initial-unowned-database\tERROR " + e.getErrorCode() + " " + e.getSQLState());
                    }
                }
            }
        }
    }
}
