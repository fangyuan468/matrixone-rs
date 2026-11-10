import java.sql.*;
import java.util.*;

public class AccountPrepareProbe {
    static String url;
    static Connection connect(String user, String password) throws SQLException {
        Properties p = new Properties();
        p.setProperty("user", user); p.setProperty("password", password);
        p.setProperty("connectTimeout", "3000"); p.setProperty("socketTimeout", "5000");
        p.setProperty("useSSL", "false"); p.setProperty("useServerPrepStmts", "true");
        p.setProperty("emulateUnsupportedPstmts", "false");
        return DriverManager.getConnection(url, p);
    }
    static boolean run(Statement s, String sql) {
        try { s.execute(sql); return true; } catch (SQLException e) { return false; }
    }
    static boolean login(String account, String user, String password) {
        try (Connection c = connect(account + ":" + user, password);
             Statement s = c.createStatement(); ResultSet rs = s.executeQuery("select 1")) {
            return rs.next() && rs.getInt(1) == 1;
        } catch (SQLException e) { return false; }
    }
    public static void main(String[] args) throws Exception {
        url = "jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false&allowPublicKeyRetrieval=true";
        try (Connection c = connect(args[1], System.getenv("PROBE_PASSWORD")); Statement s = c.createStatement()) {
            System.out.println("sql_prepare=" + run(s, "prepare ps from \"create account ? admin_name ? identified by ?\""));
            System.out.println("sql_set=" + run(s, "set @acct='prep_account', @admin='admin', @pw='synthetic'"));
            System.out.println("sql_execute=" + run(s, "execute ps using @acct, @admin, @pw"));
            System.out.println("sql_login=" + login("prep_account", "admin", "synthetic"));
            System.out.println("sql_duplicate_rejected=" + !run(s, "execute ps using @acct, @admin, @pw"));
            System.out.println("sql_wrong_count_rejected=" + !run(s, "execute ps using @acct"));
            run(s, "set @acct=\"bad'); drop account prep_account; --\"");
            System.out.println("sql_injection_rejected=" + !run(s, "execute ps using @acct, @admin, @pw"));
            System.out.println("sql_injection_preserves=" + login("prep_account", "admin", "synthetic"));
            run(s, "set @acct=null");
            System.out.println("sql_null_rejected=" + !run(s, "execute ps using @acct, @admin, @pw"));
            System.out.println("sql_deallocate=" + run(s, "deallocate prepare ps"));
            boolean binary = false;
            try (PreparedStatement p = c.prepareStatement("create account ? admin_name ? identified by ?")) {
                p.setString(1, "binary_account"); p.setString(2, "admin"); p.setString(3, "synthetic");
                p.execute(); binary = true;
            } catch (SQLException ignored) {}
            System.out.println("binary_execute=" + binary);
            System.out.println("binary_login=" + login("binary_account", "admin", "synthetic"));
            try (Connection tenant = connect("prep_account:admin", "synthetic"); Statement t = tenant.createStatement()) {
                boolean prep = run(t, "prepare ps from \"create account ? admin_name ? identified by ?\"");
                run(t, "set @a='illicit', @b='admin', @p='synthetic'");
                boolean execute = run(t, "execute ps using @a, @b, @p");
                System.out.println("tenant_prepare=" + prep);
                System.out.println("tenant_execute_rejected=" + !execute);
            }
            System.out.println("tenant_illicit_absent=" + !login("illicit", "admin", "synthetic"));
        }
    }
}
