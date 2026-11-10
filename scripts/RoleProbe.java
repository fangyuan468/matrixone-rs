import java.sql.*;
import java.util.Properties;

public class RoleProbe {
    static String port;
    static Connection connect(String user, String password) throws SQLException {
        Properties p = new Properties();
        p.setProperty("user", user);
        p.setProperty("password", password);
        p.setProperty("connectTimeout", "3000");
        p.setProperty("socketTimeout", "5000");
        p.setProperty("useSSL", "false");
        p.setProperty("useServerPrepStmts", "true");
        p.setProperty("emulateUnsupportedPstmts", "false");
        return DriverManager.getConnection("jdbc:mysql://127.0.0.1:" + port + "/", p);
    }
    static void step(String label, Connection c, String sql) {
        try (Statement s = c.createStatement()) {
            boolean result = s.execute(sql);
            String value = "OK";
            if (result) {
                try (ResultSet r = s.getResultSet()) {
                    value = r.next() ? String.valueOf(r.getString(1)) : "EMPTY";
                }
            }
            System.out.println(label + "\t" + value);
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
        }
    }
    static void connection(String label, String user, String password) {
        try (Connection c = connect(user, password)) {
            System.out.println(label + "\tOK");
        } catch (SQLException e) {
            System.out.println(label + "\tERROR " + e.getErrorCode() + " " + e.getSQLState());
        }
    }
    public static void main(String[] args) throws Exception {
        port = args[0];
        try (Connection sys = connect(args[1], System.getenv("PROBE_PASSWORD"))) {
            step("create-account", sys, "create account aclprobe admin_name admin identified by 'synthetic-admin'");
            try (Connection admin = connect("aclprobe:admin", "synthetic-admin")) {
                step("create-role", admin, "create role r1");
                step("create-second-role", admin, "create role r2");
                step("create-user", admin, "create user member identified by 'synthetic-user' default role r1");
                step("create-db-fixture", admin, "create database permdb");
                step("create-table-fixture", admin, "create table permdb.t (id int)");
                step("insert-fixture", admin, "insert into permdb.t values (42)");
                connection("default-role-login", "aclprobe:member", "synthetic-user");
                connection("assigned-role-login", "aclprobe:member:r1", "synthetic-user");
                connection("unassigned-role-login", "aclprobe:member:r2", "synthetic-user");
                connection("wrong-password-login", "aclprobe:member:r1", "synthetic-wrong");
                try (Connection member = connect("aclprobe:member:r1", "synthetic-user")) {
                    step("literal", member, "select 1");
                    step("create-db-before-grant", member, "create database before_grant");
                    step("table-before-grant", member, "select id from permdb.t");
                    step("grant-create-db", admin, "grant create database on account * to r1");
                    step("create-db-after-grant", member, "create database after_grant");
                    step("revoke-create-db", admin, "revoke create database on account * from r1");
                    step("create-db-after-revoke", member, "create database after_revoke");
                    step("grant-table-select", admin, "grant select on table permdb.t to r1");
                    step("table-after-grant", member, "select id from permdb.t");
                    try (PreparedStatement prep = member.prepareStatement("select id from permdb.t where id=?")) {
                        prep.setInt(1, 42);
                        try (ResultSet r = prep.executeQuery()) {
                            System.out.println("prepared-before-revoke\t" + (r.next() ? r.getString(1) : "EMPTY"));
                        }
                        step("revoke-table-select", admin, "revoke select on table permdb.t from r1");
                        step("table-after-revoke", member, "select id from permdb.t");
                        try (ResultSet r = prep.executeQuery()) {
                            System.out.println("prepared-after-revoke\t" + (r.next() ? r.getString(1) : "EMPTY"));
                        } catch (SQLException e) {
                            System.out.println("prepared-after-revoke\tERROR " + e.getErrorCode() + " " + e.getSQLState());
                        }
                    } catch (SQLException e) {
                        System.out.println("prepared-setup\tERROR " + e.getErrorCode() + " " + e.getSQLState());
                    }
                    step("grant-role", admin, "grant r2 to member");
                    connection("newly-assigned-role-login", "aclprobe:member:r2", "synthetic-user");
                    step("revoke-role", admin, "revoke r2 from member");
                    connection("revoked-role-login", "aclprobe:member:r2", "synthetic-user");
                    step("drop-user", admin, "drop user member");
                    step("literal-after-drop", member, "select 1");
                    connection("dropped-user-login", "aclprobe:member:r1", "synthetic-user");
                }
            }
        }
    }
}
