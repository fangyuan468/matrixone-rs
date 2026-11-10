import java.sql.*;
import java.util.*;

public class AdminRoleProbe {
    static String url;
    static Connection connect(String user, String password) throws SQLException {
        Properties p = new Properties();
        p.setProperty("user", user);
        p.setProperty("password", password);
        p.setProperty("connectTimeout", "3000");
        p.setProperty("socketTimeout", "5000");
        p.setProperty("useSSL", "false");
        return DriverManager.getConnection(url, p);
    }
    static void check(String label, String user, String password, String database) {
        boolean login = false, query = false, create = false;
        try (Connection c = connect(user, password); Statement s = c.createStatement()) {
            login = true;
            try (ResultSet rs = s.executeQuery("select 1")) { query = rs.next() && rs.getInt(1) == 1; }
            try { s.execute("create database " + database); create = true; }
            catch (SQLException ignored) {}
        } catch (SQLException ignored) {}
        System.out.println(label + " login=" + login + " select=" + query + " create_database=" + create);
    }
    public static void main(String[] args) throws Exception {
        url = "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&allowPublicKeyRetrieval=true";
        try (Connection c = connect(args[1], System.getenv("PROBE_PASSWORD")); Statement s = c.createStatement()) {
            s.execute("create account roletest admin_name 'admin' identified by 'synthetic-only'");
        }
        check("default", "roletest:admin", "synthetic-only", "db_default");
        check("explicit", "roletest:admin:accountadmin", "synthetic-only", "db_explicit");
        check("uppercase", "ROLETEST:admin:ACCOUNTADMIN", "synthetic-only", "db_uppercase");
        check("uppercase_account", "ROLETEST:admin:accountadmin", "synthetic-only", "db_upperaccount");
        check("uppercase_role", "roletest:admin:ACCOUNTADMIN", "synthetic-only", "db_upperrole");
        check("hash", "roletest#admin#accountadmin", "synthetic-only", "db_hash");
        check("public", "roletest:admin:public", "synthetic-only", "db_public");
        check("unknown_role", "roletest:admin:no_such_role", "synthetic-only", "db_badrole");
        check("unknown_user", "roletest:nobody:accountadmin", "synthetic-only", "db_baduser");
        check("bad_password", "roletest:admin:accountadmin", "invalid", "db_badpassword");
    }
}
