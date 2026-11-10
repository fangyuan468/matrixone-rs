import java.sql.*;
import java.util.Properties;

public class InListProbe {
    static String[] queries = {
        "select 1 in (1,2)", "select 3 in (1,2)",
        "select 1 in (1,null)", "select 2 in (1,null)",
        "select null in (1,2)", "select 1 not in (1,null)",
        "select 2 not in (1,null)", "select 3 not in (1,2)",
        "select (1,2) in ((1,null),(1,2))", "select (1,2) in ((1,null))",
        "select (1,2) not in ((1,null),(2,2))", "select (1,null) in ((2,2))",
        "select 1 in (1.0, 2)", "select 'a' in ('a','b')", "select 'a' in ('A','b')",
        "select 1 in ('1','2')", "select 1 in (1,'not-a-number')", "select 2 in (1,'not-a-number')",
        "select null in (1,'not-a-number')", "select 1 in (1,null,'not-a-number')",
        "select v in (0.1,0.3) from in_float_probe",
        "select 0.1 in (v) from in_float_probe",
        "select v in (0.10000000001,2.0) from in_float_probe",
        "select v = 0.10000000001 from in_float_probe"
    };
    public static void main(String[] args) throws Exception {
        Properties p = new Properties();
        p.setProperty("user", args[1]); p.setProperty("password", System.getenv("PROBE_PASSWORD"));
        p.setProperty("connectTimeout", "3000"); p.setProperty("socketTimeout", "5000"); p.setProperty("useSSL", "false");
        try (Connection c = DriverManager.getConnection("jdbc:mysql://127.0.0.1:" + args[0] + "/?useSSL=false", p);
             Statement s = c.createStatement()) {
            s.execute("create database in_list_probe");
            s.execute("use in_list_probe");
            s.execute("create table in_float_probe(v float)");
            s.execute("insert into in_float_probe values(0.1)");
            for (String query : queries) {
                try (ResultSet rs = s.executeQuery(query)) {
                    rs.next(); String value = rs.getString(1);
                    System.out.println(query + "\t" + (value == null ? "NULL" : value));
                } catch (SQLException e) { System.out.println(query + "\tERROR " + e.getErrorCode()); }
            }
        }
    }
}
